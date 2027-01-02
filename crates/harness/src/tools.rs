//! Built-in tool registry. Every tool call is checked against tool egress
//! before it runs, and unknown tools are reported explicitly.

use crate::attribution::AttributionError;
use crate::board::Board;
use crate::chat_attachments::{AttachmentKind, AttachmentStore};
use crate::execution::{Isolation, ManagedProcess};
use crate::extension_catalog::{ExtensionKind, ExtensionManager, ExtensionScope};
use crate::journal::Journal;
use crate::memory_graph::{
    MemoryEntry, MemoryEvidence, MemoryGraphStore, MemoryKind, MemoryScope, MemoryStatus,
};
use crate::sandbox::Sandbox;
use crate::secret_store::SecretStore;
use crate::types::Revision;
use crate::workspace::Workspace;
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

mod byte_page;
mod fit_text_page;
mod numbered_read;
use byte_page::format_byte_page;

mod ast;
mod edit_diff;
mod mcp;
mod memory;
mod schedule;
mod schema;
mod skills;
#[cfg(test)]
mod tests;
mod web;

use self::ast::{call_ast, walk};
use self::edit_diff::{closest_line_hint, collect_files, format_edit_diff};
use self::mcp::{call_mcp, call_plugin_settings};
pub(crate) use self::mcp::{MCP_OUTPUT_PREFIX, MCP_STREAM_CHARS, PLUGIN_OUTPUT_PREFIX};
use self::memory::{call_dream, call_event_memory, call_memory};
use self::schedule::call_schedule;
pub use self::schema::{arg_str, args, schema, schemas};
pub(crate) use self::skills::validate_skill;
use self::skills::{call_skill_manage, call_skill_view, call_skills_list};
use self::web::{
    call_provider_capability, call_provider_models_list, call_web_search, validate_render_html,
};
pub(crate) use byte_page::{byte_page_model_view, repage_tool_result};
pub(crate) use fit_text_page::fit_text_page;
pub(crate) use numbered_read::repage_numbered_read;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    Interrupted(&'static str),
    Missing(String),
    EgressDenied(String),
    /// Authorization or scope refusal: the caller's identity or its allowed
    /// scope forbids the call (wrong sender, another card, another project,
    /// plugin or policy Deny). Terminal: the model cannot correct it.
    Denied(String),
    BadArguments(String),
    Workspace(String),
    Io(String),
    InteractionPending(String),
    SpendingPaused(String),
    ForgePending(Box<crate::forge_wait::Parked>),
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interrupted(reason) => f.write_str(reason),
            Self::Missing(name) => write!(f, "missing tool: {name}"),
            Self::EgressDenied(name) => write!(f, "egress denied for tool: {name}"),
            Self::Denied(msg) => write!(f, "denied: {msg}"),
            Self::BadArguments(msg) => write!(f, "bad arguments: {msg}"),
            Self::Workspace(msg) => write!(f, "workspace error: {msg}"),
            Self::Io(msg) => write!(f, "tool error: {msg}"),
            Self::InteractionPending(id) => write!(f, "waiting for interaction {id}"),
            Self::SpendingPaused(reason) => f.write_str(reason),
            Self::ForgePending(wait) => f.write_str(&wait.label()),
        }
    }
}
impl std::error::Error for ToolError {}

impl ToolError {
    /// A tool error a worker can correct on the next turn, so returning it to
    /// the model is better than ending the run. A mis-targeted edit
    /// (`old_string` absent) or bad arguments are the model's mistake: it can
    /// re-read and retry within the turn limit. Dead endpoints, missing tools,
    /// denied egress, authorization and scope refusals (`Denied`), interrupts
    /// and pending waits are not the model's to fix and stay terminal.
    pub(crate) fn recoverable(&self) -> bool {
        matches!(self, Self::Workspace(_) | Self::BadArguments(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub output: String,
    pub log_handle: Option<String>,
    pub revision: Option<Revision>,
}

pub(crate) enum Authorization {
    Allow(crate::tool_call_policy::Allowance),
    Pending(String),
    Deny(crate::tool_call_policy::Denial),
}

impl Authorization {
    pub(crate) fn result(self) -> Result<Option<String>, String> {
        match self {
            Self::Allow(_) => Ok(None),
            Self::Pending(id) => Ok(Some(id)),
            Self::Deny(denial) => Err(denial.reason()),
        }
    }
}

/// Dispatchers choose the wait and present the question. The policy decides
/// again with the answer before the dispatcher starts the tool.
pub(crate) fn authorize(
    run: &crate::run_context::RunContext<'_>,
    ctx: &ToolContext<'_>,
    call: crate::tool_call_policy::Call<'_>,
    dispatch: crate::tool_call_policy::Dispatch<'_>,
    wait: std::time::Duration,
    cancelled: impl Fn() -> bool,
    on_pending: impl FnOnce(&crate::tool_permissions::ApprovalRequest),
    on_heartbeat: Option<&dyn Fn()>,
) -> Authorization {
    use crate::tool_call_policy::{decide, Decision, Denial};
    match decide(run, ctx, call, &dispatch, None) {
        Decision::Allow(allow) => Authorization::Allow(allow),
        Decision::Deny(denial) => Authorization::Deny(denial),
        Decision::Ask(question) => match question.wait(wait, cancelled, on_pending, on_heartbeat) {
            Ok(Ok(answer)) => match decide(run, ctx, call, &dispatch, Some(answer)) {
                Decision::Allow(allow) => Authorization::Allow(allow),
                Decision::Deny(denial) => Authorization::Deny(denial),
                Decision::Ask(_) => unreachable!("an answered question cannot ask again"),
            },
            Ok(Err(id)) => Authorization::Pending(id),
            Err(reason) => Authorization::Deny(Denial::Rule(reason)),
        },
    }
}

/// Optional controller services available to knowledge tools. The tools fail
/// explicitly when a service is missing; they never fabricate a result.
#[derive(Clone, Default)]
pub struct ToolServices<'a> {
    pub platform: crate::platform::PlatformCapabilities,
    pub profile: Option<Arc<crate::profiles::Profile>>,
    pub memory: Option<Arc<MemoryGraphStore>>,
    #[doc(hidden)]
    pub event_memory: Option<crate::event_memory::View>,
    pub extensions: Option<Arc<ExtensionManager>>,
    pub schedules: Option<Arc<crate::scheduler::ScheduleStore>>,
    pub messaging: Option<Arc<crate::messaging::Messaging>>,
    pub plugins: Option<Arc<crate::plugin_api::PluginStore>>,
    pub lsp: Option<Arc<crate::lsp::LspSettings>>,
    pub providers: Option<&'a crate::provider_config::ProviderStore>,
    pub concurrency: Option<Arc<crate::concurrency::ConcurrencyGate>>,
    pub agent: Option<String>,
    pub project: Option<String>,
    pub attachment_scope: Option<(Arc<AttachmentStore>, String)>,
    pub state_dir: Option<PathBuf>,
    #[doc(hidden)]
    pub resources: Option<Arc<crate::resource_guard::Store>>,
    /// Resource-guard owner for work without a run or session. Only the
    /// guard reads it; `ToolContext::card_id` keeps its usual meaning.
    #[doc(hidden)]
    pub resource_owner: Option<String>,
    /// Local documentation cache. The docs tools fail explicitly when it is
    /// missing; they never fabricate a result.
    pub docs: Option<Arc<crate::docs_cache::DocsStore>>,
    /// Stored secrets, used only to mask credentials in doc text.
    pub secrets: Option<Arc<SecretStore>>,
    /// The remote tool bridge for a card run whose project lives on an SSH
    /// remote (see card_run_lifecycle/ssh.rs). When present, workspace tools
    /// execute on the remote host through the helper protocol; there is no
    /// local fallback. `None` for every local run.
    pub remote: Option<Arc<crate::card_run_lifecycle::SshBridge>>,
}

pub struct ToolContext<'a> {
    pub root: PathBuf,
    pub workspace: Arc<Workspace>,
    pub card_id: String,
    pub owner: String,
    pub services: ToolServices<'a>,
    pub board: Option<Arc<Board>>,
    pub journal: Option<Arc<Journal>>,
}

impl ToolContext<'_> {
    /// Owner of resource-guard tickets for work without a run or session.
    pub(crate) fn resource_owner(&self) -> &str {
        self.services
            .resource_owner
            .as_deref()
            .unwrap_or(&self.card_id)
    }

    pub(crate) fn tool_images(
        &self,
        tool: &str,
        output: &str,
    ) -> impl Iterator<Item = crate::agent::ImageInput> + '_ {
        let (ids, kind) = match tool {
            "browser" => {
                let id = serde_json::from_str::<Value>(output)
                    .ok()
                    .and_then(|v| v["attachment_id"].as_str().map(str::to_owned));
                (id.into_iter().collect(), AttachmentKind::Screenshot)
            }
            "provider_image_generate" | "provider_image_edit" => (
                output
                    .lines()
                    .rev()
                    .find_map(|line| line.strip_prefix("attachment_id: "))
                    .map(str::to_owned)
                    .into_iter()
                    .collect(),
                AttachmentKind::Generated,
            ),
            "mcp" => {
                let payload = output
                    .lines()
                    .find_map(|line| line.strip_prefix(MCP_OUTPUT_PREFIX));
                let ids = payload
                    .and_then(|payload| serde_json::from_str::<Value>(payload).ok())
                    .and_then(|mut value| {
                        value["content"].take().as_array().map(|parts| {
                            parts
                                .iter()
                                .filter_map(|part| {
                                    (part["type"] == "image")
                                        .then(|| part["attachment_id"].as_str().map(str::to_owned))
                                        .flatten()
                                })
                                .collect()
                        })
                    })
                    .unwrap_or_default();
                (ids, AttachmentKind::Mcp)
            }
            _ => (Vec::new(), AttachmentKind::Upload),
        };
        ids.into_iter().filter_map(move |id| {
            let (store, session) = self.services.attachment_scope.as_ref()?;
            let record = store.get(&id).ok().flatten()?;
            if record.kind != kind
                || &record.session_id != session
                || !crate::chat_attachments::is_inline_image(&record.mime)
            {
                return None;
            }
            record.image_input().ok()
        })
    }
}

#[derive(Clone, Copy)]
pub struct InteractionContext<'a> {
    pub controller: &'a crate::controller::Controller,
    pub card_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
}

pub(crate) struct ToolRun<'a> {
    pub kind: crate::run_context::RunKind,
    pub interaction: InteractionContext<'a>,
    pub lifecycle: Option<&'a crate::lifecycle::Lifecycle>,
    pub worker_run_id: Option<&'a str>,
    pub resource_call: Option<(&'a str, &'a str)>,
    pub resource_progress: Option<&'a std::sync::mpsc::Sender<Value>>,
    pub spending: Option<&'a crate::spending::RunSpend<'a>>,
    pub plan_read_only: bool,
    pub agent: &'a str,
    pub tool_allow: &'a [String],
    pub subagent: bool,
    pub wait: std::time::Duration,
    pub forge_window: std::time::Duration,
    pub park_forge: bool,
    pub observer: Option<&'a (dyn Fn(crate::chat_model::ChatEvent) + Sync)>,
    pub editor: Option<&'a crate::editor_chat::Editor<'a>>,
    pub editor_turn: Option<i64>,
    pub cancellation: Option<&'a crate::subagents::Cancellation>,
    pub environment: Option<&'a crate::environments::Runtime>,
    pub chat_session: Option<&'a std::sync::Mutex<Option<crate::sessions::Session>>>,
    pub chat_input: &'a str,
    pub chat_attachments: &'a [&'a str],
    pub context_budget: Option<usize>,
    #[cfg(target_os = "linux")]
    pub workstation: Option<&'a crate::workstation::Run>,
}

pub(crate) type DeferredCheckpoint<'a> = (crate::checkpoints::RunScope<'a>, usize);

/// The Cargo default of a tool applies only to a project root with a manifest.
fn default_cargo<'a>(root: &Path, command: &'a str) -> Result<&'a str, ToolError> {
    if root.join("Cargo.toml").is_file() {
        return Ok(command);
    }
    Err(ToolError::BadArguments(
        "The project root has no Cargo.toml, so there is no default command. Pass `command` with the check that this project uses.".into(),
    ))
}

const SHELL_STDOUT_HEAD: usize = 16 * 1024;
const SHELL_STDOUT_TAIL: usize = 48 * 1024;
const SHELL_STDERR_HEAD: usize = 2 * 1024;
const SHELL_STDERR_TAIL: usize = 6 * 1024;

fn optional_command<'a>(
    args: &'a Value,
    ctx: &ToolContext,
    default: &'a str,
) -> Result<&'a str, ToolError> {
    match args.get("command") {
        None | Some(Value::Null) => default_cargo(&ctx.root, default),
        Some(Value::String(command)) if command.trim().is_empty() => {
            default_cargo(&ctx.root, default)
        }
        Some(Value::String(command)) => Ok(command.as_str()),
        Some(_) => Err(ToolError::BadArguments("command must be a string".into())),
    }
}

fn shell_program(docker: bool) -> &'static str {
    if cfg!(unix) && !docker && Path::new("/bin/bash").is_file() {
        "/bin/bash"
    } else {
        "sh"
    }
}

fn timeout_program(docker: bool) -> &'static str {
    if docker {
        "timeout"
    } else {
        "/usr/bin/timeout"
    }
}

fn timeout_wrapper_args<'a>(
    docker: bool,
    duration: &'a str,
    shell: &'a str,
    command: &'a str,
) -> Vec<&'a str> {
    let mut args = Vec::from(if docker {
        ["-k", "1"].as_slice()
    } else {
        ["--kill-after=1s"].as_slice()
    });
    args.extend([duration, shell, "-c", command]);
    args
}

fn truncate_head_tail(text: &str, head_bytes: usize, tail_bytes: usize, label: &str) -> String {
    let cap = head_bytes + tail_bytes;
    if text.len() <= cap {
        return text.to_string();
    }
    let head_end = text.floor_char_boundary(head_bytes.min(text.len()));
    let tail_start = text.ceil_char_boundary(text.len().saturating_sub(tail_bytes));
    if head_end >= tail_start {
        return text.to_string();
    }
    let omitted = tail_start - head_end;
    let head = &text[..head_end];
    let tail = &text[tail_start..];
    let mut out = String::with_capacity(head.len() + tail.len() + 128);
    out.push_str(head);
    if label.is_empty() {
        out.push_str(&format!(
            "\n[output truncated at {cap} bytes; {omitted} bytes omitted from middle; rerun with a narrower command, e.g. head or tail]\n"
        ));
    } else {
        out.push_str(&format!(
            "\n[{label} truncated at {cap} bytes; {omitted} bytes omitted from middle]\n"
        ));
    }
    out.push_str(tail);
    out
}

fn format_git_output(notice: &str, output: &std::process::Output) -> String {
    if output.status.success() {
        let body = String::from_utf8_lossy(&output.stdout);
        format!(
            "{notice}{}",
            truncate_head_tail(&body, SHELL_STDOUT_HEAD, SHELL_STDOUT_TAIL, "")
        )
    } else {
        let body = String::from_utf8_lossy(&output.stderr);
        format!(
            "{notice}exit {}\n{}",
            output.status.code().unwrap_or(-1),
            truncate_head_tail(&body, SHELL_STDOUT_HEAD, SHELL_STDOUT_TAIL, "stderr")
        )
    }
}

fn capture_tool<T>(
    checkpoint: Option<DeferredCheckpoint<'_>>,
    root: &Path,
    name: &str,
    execute: impl FnOnce() -> Result<T, ToolError>,
) -> Result<T, ToolError> {
    if let Some((scope, step)) = checkpoint {
        scope
            .store
            .capture_tool(scope, root, step, name, execute)
            .map_err(|error| {
                ToolError::Workspace(format!("Could not capture pre-tool checkpoint: {error}"))
            })?
    } else {
        execute()
    }
}

/// Network policy for tool egress, separate from model inference routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkPolicy {
    Online,
    LocalOnly,
    Offline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    RepoMap,
    Diagnostics,
    Edit,
    Shell,
    ResourceAcquire,
    ResourceWait,
    ResourceRelease,
    ResourceStatus,
    ResourceRun,
    Terminal,
    Tests,
    GitStatus,
    GitDiff,
    ForgeStatus,
    ForgeWait,
    WebLookup,
    WebFetch,
    AskOperator,
    Question,
    Render,
    SecretRequest,
    RootRequest,
    Notify,
    Browser,
    BoardInspect,
    BoardWrite(crate::board_tools::WriteTool),
    Delegate,
    SessionRecover,
    AgentMessage,
    Memory,
    Dream,
    EventMemoryDescribe,
    EventMemorySearch,
    EventMemoryRead,
    EventMemoryQuery,
    ContextView,
    ContextEdit,
    SkillManage,
    SkillsList,
    SkillView,
    Schedule,
    Mcp,
    Ast,
    WebSearch,
    PluginSettings,
    ProviderModelsList,
    ProviderSearch,
    ProviderImageGenerate,
    ProviderImageEdit,
    Task,
    Runbook,
    AgentsList,
    AgentShow,
    ToolCatalog,
    SettingsShow,
    ProfilesList,
    ProfileShow,
    PermissionsShow,
    UsageShow,
    RecipesList,
    ProvidersList,
    ProviderTest,
    CardTranscriptRead,
    MemorySearch,
    DocsList,
    HandbookSearch,
    DocsSearch,
    DocsRead,
    DocsAdd,
    DocsRefresh,
}

impl Builtin {
    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Glob => "glob",
            Self::Grep => "grep",
            Self::Symbol => "symbol_navigation",
            Self::RepoMap => "repo_map",
            Self::Diagnostics => "diagnostics",
            Self::Edit => "attributed_edit",
            Self::Shell => "managed_shell",
            Self::ResourceAcquire => "resource_acquire",
            Self::ResourceWait => "resource_wait",
            Self::ResourceRelease => "resource_release",
            Self::ResourceStatus => "resource_status",
            Self::ResourceRun => "resource_run",
            Self::Terminal => "terminal",
            Self::Tests => "tests",
            Self::GitStatus => "git_status",
            Self::GitDiff => "git_diff",
            Self::ForgeStatus => "forge_status",
            Self::ForgeWait => "forge_wait",
            Self::WebLookup => "web_lookup",
            Self::WebFetch => "web_fetch",
            Self::AskOperator => "ask_operator",
            Self::Question => "question",
            Self::Render => "render",
            Self::SecretRequest => "secret_request",
            Self::RootRequest => crate::root_access::TOOL,
            Self::Notify => "notify",
            Self::Browser => "browser",
            Self::BoardInspect => "board_inspect",
            Self::BoardWrite(tool) => tool.name(),
            Self::Delegate => "delegate",
            Self::SessionRecover => "session_recover",
            Self::AgentMessage => "agent_message",
            Self::Memory => "memory",
            Self::Dream => "dream",
            Self::EventMemoryDescribe => "event_memory_describe",
            Self::EventMemorySearch => "event_memory_search",
            Self::EventMemoryRead => "event_memory_read",
            Self::EventMemoryQuery => "event_memory_query",
            Self::ContextView => "context_view",
            Self::ContextEdit => "context_edit",
            Self::SkillManage => "skill_manage",
            Self::SkillsList => "skills_list",
            Self::SkillView => "skill_view",
            Self::Schedule => "schedule",
            Self::Mcp => "mcp",
            Self::Ast => "ast",
            Self::WebSearch => "web_search",
            Self::PluginSettings => "plugin_settings",
            Self::ProviderModelsList => "provider_models_list",
            Self::ProviderSearch => "provider_web_search",
            Self::ProviderImageGenerate => "provider_image_generate",
            Self::ProviderImageEdit => "provider_image_edit",
            Self::Task => "task",
            Self::Runbook => "runbook",
            Self::AgentsList => "agents_list",
            Self::AgentShow => "agent_show",
            Self::ToolCatalog => "tool_catalog",
            Self::SettingsShow => "settings_show",
            Self::ProfilesList => "profiles_list",
            Self::ProfileShow => "profile_show",
            Self::PermissionsShow => "permissions_show",
            Self::UsageShow => "usage_show",
            Self::RecipesList => "recipes_list",
            Self::ProvidersList => "providers_list",
            Self::ProviderTest => "provider_test",
            Self::CardTranscriptRead => "card_transcript_read",
            Self::MemorySearch => "memory_search",
            Self::DocsList => "docs_list",
            Self::HandbookSearch => "handbook_search",
            Self::DocsSearch => "docs_search",
            Self::DocsRead => "docs_read",
            Self::DocsAdd => "docs_add",
            Self::DocsRefresh => "docs_refresh",
        }
    }

    pub fn all() -> Vec<Self> {
        let mut tools = vec![
            Self::Read,
            Self::Glob,
            Self::Grep,
            Self::Symbol,
            Self::RepoMap,
            Self::Diagnostics,
            Self::Edit,
            Self::Shell,
            Self::ResourceAcquire,
            Self::ResourceWait,
            Self::ResourceRelease,
            Self::ResourceStatus,
            Self::ResourceRun,
            Self::Terminal,
            Self::Tests,
            Self::GitStatus,
            Self::GitDiff,
            Self::ForgeStatus,
            Self::ForgeWait,
            Self::WebLookup,
            Self::WebFetch,
            Self::AskOperator,
            Self::Question,
            Self::Render,
            Self::SecretRequest,
            Self::RootRequest,
            Self::Notify,
            Self::Browser,
            Self::BoardInspect,
            Self::Delegate,
            Self::SessionRecover,
            Self::AgentMessage,
            Self::Memory,
            Self::Dream,
            Self::EventMemoryDescribe,
            Self::EventMemorySearch,
            Self::EventMemoryRead,
            Self::EventMemoryQuery,
            Self::ContextView,
            Self::ContextEdit,
            Self::SkillManage,
            Self::SkillsList,
            Self::SkillView,
            Self::Schedule,
            Self::Mcp,
            Self::Ast,
            Self::WebSearch,
            Self::PluginSettings,
            Self::ProviderModelsList,
            Self::ProviderSearch,
            Self::ProviderImageGenerate,
            Self::ProviderImageEdit,
            Self::Task,
            Self::Runbook,
            Self::AgentsList,
            Self::AgentShow,
            Self::ToolCatalog,
            Self::SettingsShow,
            Self::ProfilesList,
            Self::ProfileShow,
            Self::PermissionsShow,
            Self::UsageShow,
            Self::RecipesList,
            Self::ProvidersList,
            Self::ProviderTest,
            Self::CardTranscriptRead,
            Self::MemorySearch,
            Self::DocsList,
            Self::HandbookSearch,
            Self::DocsSearch,
            Self::DocsRead,
            Self::DocsAdd,
            Self::DocsRefresh,
        ];
        tools.extend(
            crate::board_tools::WRITE_TOOLS
                .into_iter()
                .map(Self::BoardWrite),
        );
        tools
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::all().into_iter().find(|tool| tool.name() == name)
    }

    pub fn needs_network(self) -> bool {
        matches!(
            self,
            Self::WebLookup
                | Self::WebFetch
                | Self::Mcp
                | Self::WebSearch
                | Self::Browser
                | Self::ForgeStatus
                | Self::ForgeWait
                | Self::Runbook
                | Self::ProviderTest
                | Self::ProviderSearch
                | Self::ProviderImageGenerate
                | Self::ProviderImageEdit
                | Self::DocsAdd
                | Self::DocsRefresh
        )
    }

    fn may_write_workspace(self, args: &Value) -> bool {
        match self {
            // Git status/diff and LSP can invoke repo-configured callbacks or commands
            // inside the worker sandbox. MCP has no read-only guarantee here.
            Self::Edit
            | Self::Shell
            | Self::ResourceRun
            | Self::Tests
            | Self::Diagnostics
            | Self::GitStatus
            | Self::GitDiff
            | Self::Mcp
            | Self::ProviderImageGenerate
            | Self::ProviderImageEdit => true,
            Self::Terminal => matches!(args["action"].as_str(), Some("reset" | "close")),
            Self::SkillManage => matches!(
                args["action"].as_str(),
                Some("create" | "patch" | "delete" | "write_file" | "remove_file")
            ),
            Self::Ast => args["action"] == "rewrite" && args["apply"] == true,
            _ => false,
        }
    }

    fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
        args.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::BadArguments(format!("missing string '{key}'")))
    }

    fn call_interaction(
        self,
        args: &Value,
        ctx: &ToolContext,
        run: &ToolRun<'_>,
        preview_limit: usize,
    ) -> Result<ToolResult, ToolError> {
        use crate::chat_model::ChatEvent;
        use crate::interactions::{Kind, State};
        use crate::notifications::NotificationKind;

        let scope = run.interaction;
        let controller = scope.controller;
        let project = ctx
            .services
            .project
            .as_deref()
            .ok_or_else(|| ToolError::Workspace("no project".into()))?;
        let make_result = |output| {
            Ok(ToolResult {
                output,
                log_handle: None,
                revision: None,
            })
        };
        let mut root = None;
        let (kind, mut payload) = match self {
            Self::AskOperator => {
                let prompt = Self::arg_str(args, "prompt")?;
                (
                    Kind::Question,
                    json!({"questions":[{"question":prompt,"header":"Question","options":[]}]}),
                )
            }
            Self::Question => {
                let questions: Vec<QuestionInput> =
                    serde_json::from_value(args["questions"].clone())
                        .map_err(|_| ToolError::BadArguments("invalid questions array".into()))?;
                if !(1..=4).contains(&questions.len())
                    || questions.iter().any(|question| !question.valid())
                {
                    return Err(ToolError::BadArguments("provide 1-4 questions, each with question text, a short header and unique option labels".into()));
                }
                (Kind::Question, json!({"questions": questions}))
            }
            Self::Render => {
                let title = required_text(args, "title", 120)?;
                let mode = Self::arg_str(args, "await")?;
                if !matches!(mode, "now" | "later" | "none") {
                    return Err(ToolError::BadArguments(
                        "await must be now, later, or none".into(),
                    ));
                }
                let payload = match (args.get("html"), args.get("ui")) {
                    (Some(html), None) => {
                        let html = html
                            .as_str()
                            .filter(|html| !html.trim().is_empty() && html.len() <= 200_000)
                            .ok_or_else(|| {
                                ToolError::BadArguments(
                                    "html must be nonempty and at most 200 KB".into(),
                                )
                            })?;
                        validate_render_html(html)?;
                        json!({"title":title,"html":html,"await":mode})
                    }
                    (None, Some(ui)) => {
                        let ui = ui
                            .as_str()
                            .filter(|ui| !ui.trim().is_empty() && ui.len() <= 200_000)
                            .ok_or_else(|| {
                                ToolError::BadArguments(
                                    "ui must be nonempty and at most 200 KB".into(),
                                )
                            })?;
                        crate::openui::check(ui).map_err(|invalid| {
                            ToolError::BadArguments(format!(
                                "ui is not a valid openui-lang program: {invalid}. Nothing was shown. Correct it and call render again."
                            ))
                        })?;
                        json!({"title":title,"ui":ui,"await":mode})
                    }
                    _ => {
                        return Err(ToolError::BadArguments(
                            "provide exactly one of html or ui".into(),
                        ))
                    }
                };
                (Kind::Render, payload)
            }
            Self::SecretRequest => {
                let label = required_text(args, "label", 120)?;
                let reason = required_text(args, "reason", 1000)?;
                let env = Self::arg_str(args, "env")?;
                if !is_env_name(env) {
                    return Err(ToolError::BadArguments("invalid environment name".into()));
                }
                let mut payload = json!({"label":label,"reason":reason,"env":env});
                if args.get("placeholder").is_some() {
                    payload["placeholder"] = json!(required_text(args, "placeholder", 80)?);
                }
                if args.get("save_as").is_some() {
                    let name = Self::arg_str(args, "save_as")?;
                    if !is_secret_name(name) {
                        return Err(ToolError::BadArguments("invalid stored secret name".into()));
                    }
                    payload["save_as"] = json!(name);
                }
                (Kind::Secret, payload)
            }
            Self::RootRequest => {
                let mut prepared = crate::root_access::prepare(controller, project, args)
                    .map_err(ToolError::Workspace)?;
                let payload = std::mem::take(&mut prepared.payload);
                root = Some(prepared);
                (Kind::Root, payload)
            }
            Self::Notify => {
                let title = required_text(args, "title", 120)?;
                let body = if args.get("body").is_some() {
                    required_text(args, "body", 500)?
                } else {
                    ""
                };
                let level = if args.get("level").is_some() {
                    Self::arg_str(args, "level")?
                } else {
                    "info"
                };
                let kind = match level {
                    "info" => NotificationKind::Info,
                    "warning" => NotificationKind::Warning,
                    "error" => NotificationKind::Error,
                    _ => {
                        return Err(ToolError::BadArguments(
                            "level must be info, warning, or error".into(),
                        ))
                    }
                };
                let title = crate::traces::TraceStore::redact(title);
                let body = crate::traces::TraceStore::redact(body);
                let notice = controller
                    .notifications
                    .append(kind, &title, &body, scope.card_id, scope.session_id)
                    .map_err(ToolError::Workspace)?;
                if let Some(session) = scope.session_id {
                    controller
                        .discord
                        .notify_session(session, &format!("{title}\n{body}"));
                }
                return make_result(format!("notification sent ({})", notice.id));
            }
            Self::Browser => {
                let settings = controller
                    .board
                    .project_settings(project)
                    .map_err(|err| ToolError::Workspace(err.to_string()))?;
                return controller
                    .browser
                    .call_in_run(
                        project,
                        scope.card_id,
                        scope.session_id,
                        ctx.services.attachment_scope.clone(),
                        args,
                        &settings.sandbox.browser_allowlist,
                        run.cancellation,
                        preview_limit,
                    )
                    .map_err(
                        |error| match run.cancellation.and_then(|token| token.reason()) {
                            Some(reason) => ToolError::Interrupted(reason),
                            None => ToolError::Workspace(error),
                        },
                    )
                    .and_then(make_result);
            }
            _ => unreachable!(),
        };
        if let Some(profile) = ctx.services.profile.as_deref().filter(|p| p.specialist()) {
            payload["profile_id"] = json!(profile.id);
        }
        let item = match root {
            Some(mut prepared) => {
                prepared.payload = payload;
                crate::root_access::create(
                    controller,
                    project,
                    scope.card_id,
                    scope.session_id,
                    run.agent,
                    prepared,
                )
            }
            None => controller.interactions.create(
                kind,
                project,
                scope.card_id,
                scope.session_id,
                run.agent,
                payload,
            ),
        }
        .map_err(ToolError::Workspace)?;
        // Persist the entry before sending the live event: a reconnect can
        // fetch the same row and see its current state.
        if let Some(session) = scope.session_id {
            let entry = json!({"id":item.id,"kind":kind,"title":item.title()});
            controller
                .sessions
                .append(session, "interaction", &entry.to_string())
                .map_err(|e| ToolError::Workspace(e.to_string()))?;
        }
        if let Some(observer) = run.observer {
            observer(ChatEvent::Interaction {
                id: item.id.clone(),
                kind,
                payload: item.payload.clone(),
            });
        }
        if kind == Kind::Render && item.payload["await"] == "later" {
            return make_result(format!(
                "render shown; an answer can arrive later ({})",
                item.id
            ));
        }
        let item = if item.state == State::Pending {
            let heartbeat = || {
                if let (Some(lifecycle), Some(run_id)) = (run.lifecycle, run.worker_run_id) {
                    let _ = lifecycle.heartbeat(run_id, "Waiting for operator interaction", None);
                }
            };
            let on_heartbeat: Option<&dyn Fn()> =
                (run.lifecycle.is_some() && run.worker_run_id.is_some()).then_some(&heartbeat);
            controller
                .interactions
                .wait_in_run(&item.id, run.wait, run.cancellation, on_heartbeat)
                .map_err(|error| {
                    if let Some(reason) = run
                        .cancellation
                        .and_then(|token| token.reason())
                        .filter(|reason| *reason == error)
                    {
                        if let Some(observer) = run.observer {
                            observer(ChatEvent::InteractionResolved {
                                id: item.id.clone(),
                                state: State::Expired,
                            });
                        }
                        return ToolError::Interrupted(reason);
                    }
                    ToolError::Workspace(error)
                })?
        } else {
            item
        };
        if let Some(observer) = run.observer {
            observer(ChatEvent::InteractionResolved {
                id: item.id.clone(),
                state: item.state,
            });
        }
        if item.state == State::Pending {
            if scope.card_id.is_some() {
                return Err(ToolError::InteractionPending(item.id));
            }
            let secs = run.wait.as_secs();
            let interval = if secs >= 60 && secs % 60 == 0 {
                let minutes = secs / 60;
                format!("{minutes} minute{}", if minutes == 1 { "" } else { "s" })
            } else if secs > 0 {
                format!("{secs} second{}", if secs == 1 { "" } else { "s" })
            } else {
                format!("{} milliseconds", run.wait.as_millis())
            };
            let what = match kind {
                Kind::Question => "question",
                Kind::Render => "render",
                Kind::Secret => "secret request",
                Kind::Root => "root request",
            };
            return make_result(format!(
                "no answer within {interval}; the {what} stays open"
            ));
        }
        if kind == Kind::Render && item.payload["await"] == "none" {
            return make_result(format!("render displayed ({})", item.id));
        }
        make_result(item.output())
    }

    fn git(
        self,
        sandbox: &Sandbox,
        ctx: &ToolContext,
        args: &[&str],
        checkpoint: Option<DeferredCheckpoint<'_>>,
    ) -> Result<ToolResult, ToolError> {
        if ctx.services.platform.git() == crate::platform::Git::Bundled {
            return capture_tool(checkpoint, &ctx.root, self.name(), || {
                crate::execution::controller_git()
                    .current_dir(&ctx.root)
                    .args(args)
                    .output()
                    .map(|output| ToolResult {
                        output: format_git_output("", &output),
                        log_handle: None,
                        revision: None,
                    })
                    .map_err(|err| ToolError::Io(err.to_string()))
            });
        }
        let args: Vec<_> = [
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
        let sandbox = sandbox
            .prepare_command("git", &args)
            .map_err(ToolError::Workspace)?;
        let out = capture_tool(checkpoint, &ctx.root, self.name(), || {
            sandbox
                .output(&ctx.root, "git", args)
                .map_err(ToolError::Workspace)
        })?;
        Ok(ToolResult {
            output: format_git_output(&out.notice(), &out.output),
            log_handle: None,
            revision: None,
        })
    }

    fn call(
        self,
        args: &Value,
        ctx: &ToolContext,
        run: Option<&ToolRun<'_>>,
        touched: Option<&mut std::collections::BTreeSet<PathBuf>>,
        sandbox: &Sandbox,
        formatter: Option<&crate::formatters::Formatter<'_>>,
        checkpoint: Option<DeferredCheckpoint<'_>>,
        redirect_policy: Option<&crate::web_fetch::RedirectPolicy<'_>>,
        call_id: &str,
        registry: &ToolRegistry,
        model_preview: Option<&mut Option<String>>,
    ) -> Result<ToolResult, ToolError> {
        if matches!(
            self,
            Self::Read | Self::Edit | Self::Glob | Self::Grep | Self::Symbol | Self::Diagnostics
        ) {
            if !ctx.services.platform.app_private() {
                sandbox
                    .assert_root(&ctx.root)
                    .map_err(ToolError::Workspace)?;
            }
        }
        // Under a Managed workspace policy the read/write allowlists narrow
        // every file tool. None means the unchanged baseline: the whole
        // workspace stays readable and writable.
        let access = crate::sandbox::workspace_access(
            &sandbox.settings,
            run.map(|run| run.agent).or(ctx.services.agent.as_deref()),
        )
        .map_err(ToolError::Workspace)?;
        match self {
            Self::ForgeStatus
            | Self::ForgeWait
            | Self::Delegate
            | Self::Runbook
            | Self::BoardWrite(_) => {
                unreachable!("called through registry")
            }
            Self::Task => Err(ToolError::Workspace(
                "task requires an active agent loop".into(),
            )),
            Self::Read => {
                let path = Self::arg_str(args, "path")?;
                if path.starts_with(crate::grep::PREFIX) {
                    return byte_page(
                        registry.grep_files.open(path, &ctx.root)?,
                        path,
                        args,
                        registry.preview_limit(),
                    );
                }
                if args.get("byte_offset").is_some() || args.get("max_bytes").is_some() {
                    let file = File::open(workspace_path(&ctx.root, path, access.as_ref(), false)?)
                        .map_err(|e| read_error(path, e))?;
                    if let Some(paths) = touched {
                        paths.insert(ctx.root.join(path));
                    }
                    return byte_page(file, path, args, registry.preview_limit());
                }
                let file = File::open(workspace_path(&ctx.root, path, access.as_ref(), false)?)
                    .map_err(|e| read_error(path, e))?;
                if let Some(paths) = touched {
                    paths.insert(ctx.root.join(path));
                }
                read_line_window(file, path, args, registry.preview_limit(), model_preview)
            }
            Self::Glob => {
                let pattern = Self::arg_str(args, "pattern")?;
                let glob = crate::glob_pattern::GlobPattern::new(pattern).map_err(|err| {
                    ToolError::BadArguments(format!("{err} {}", crate::glob_pattern::SYNTAX))
                })?;
                let mut found = Vec::new();
                collect_files(&ctx.root, &glob, &mut found);
                // A Managed allowlist narrows the visible set.
                if let Some(access) = access.as_ref() {
                    found.retain(|path| access.can_read(path));
                }
                found.sort();
                Ok(ToolResult {
                    output: if found.is_empty() {
                        format!(
                            "No files match {pattern:?}. {}",
                            crate::glob_pattern::SYNTAX
                        )
                    } else {
                        found.join("\n")
                    },
                    log_handle: None,
                    revision: None,
                })
            }
            Self::Grep => crate::grep::search(
                args,
                ctx,
                &registry.grep_files,
                run.and_then(|run| run.cancellation),
                registry.save_grep,
                touched,
                || {
                    let mut files = walk(&ctx.root);
                    // A Managed allowlist narrows the searchable set.
                    if let Some(access) = access.as_ref() {
                        files.retain(|file| {
                            file.strip_prefix(&ctx.root)
                                .is_ok_and(|relative| access.can_read(&relative.to_string_lossy()))
                        });
                    }
                    files.sort_unstable();
                    files
                },
            ),
            Self::RepoMap => {
                let mut focus: crate::repo_map::Focus = serde_json::from_value(args.clone())
                    .map_err(|err| ToolError::BadArguments(err.to_string()))?;
                focus
                    .validate()
                    .map_err(|err| ToolError::BadArguments(err.into()))?;
                let project = ctx
                    .services
                    .project
                    .as_deref()
                    .and_then(|id| ctx.board.as_ref()?.project(id).ok());
                if project
                    .as_ref()
                    .is_some_and(|project| project.directory.is_none())
                {
                    return Err(ToolError::Workspace(
                        "This project has no enrolled checkout.".into(),
                    ));
                }
                if let Some(run) = run {
                    focus.mentions = run.chat_input.chars().take(16_384).collect();
                }
                focus.focus_paths.extend(
                    ctx.workspace
                        .deltas_for(&ctx.card_id)
                        .into_iter()
                        .take(64)
                        .map(|delta| delta.path),
                );
                let budget = crate::repo_map::budget(
                    focus.budget.or(sandbox.settings.repo_map_budget),
                    run.and_then(|run| run.context_budget),
                );
                let view = crate::repo_map::get(
                    &ctx.root,
                    sandbox.clone(),
                    focus,
                    budget,
                    crate::repo_map::QUERY_WAIT,
                );
                Ok(ToolResult {
                    output: view.tool_output(),
                    log_handle: None,
                    revision: None,
                })
            }
            Self::Symbol => {
                // Real symbol lookup via the tree-sitter-free definition scan:
                // fn/struct/enum/trait/impl/type/const declarations.
                let needle = Self::arg_str(args, "pattern")?;
                let mut files = walk(&ctx.root);
                files.sort_unstable();
                let mut output = String::new();
                let mut count = 0usize;
                'outer: for entry in files {
                    let relative = entry.strip_prefix(&ctx.root).unwrap().display().to_string();
                    // A Managed allowlist narrows the scanned set.
                    if access
                        .as_ref()
                        .is_some_and(|access| !access.can_read(&relative))
                    {
                        continue;
                    }
                    let Ok(text) = std::fs::read_to_string(&entry) else {
                        continue;
                    };
                    for (index, line) in text.lines().enumerate() {
                        let trimmed = line.trim_start();
                        if !is_symbol_definition(trimmed) || !trimmed.contains(&needle) {
                            continue;
                        }
                        count += 1;
                        output.push_str(&format!("{}:{}:{}\n", relative, index + 1, trimmed));
                        if count >= 200 {
                            output.push_str("[stopped at 200 definitions]\n");
                            break 'outer;
                        }
                    }
                }
                if output.is_empty() {
                    output = format!("no definitions matching {needle}").to_string();
                }
                Ok(ToolResult {
                    output,
                    log_handle: None,
                    revision: None,
                })
            }
            Self::Diagnostics => {
                // LSP-backed when the tool call names a path and an LSP
                // server is configured for its language; falls back to
                // cargo check for whole-workspace Rust diagnostics.
                if let Some(path) = args["path"]
                    .as_str()
                    .filter(|value| !value.trim().is_empty())
                {
                    let Some(settings) = ctx.services.lsp.as_ref() else {
                        return Err(ToolError::Workspace(
                            "no LSP settings; LSP support is not configured".to_string(),
                        ));
                    };
                    let text = args["text"].as_str();
                    let report = crate::lsp::diagnose_in(
                        settings,
                        &ctx.root,
                        path,
                        text,
                        sandbox,
                        crate::lsp::diagnostic_wait(),
                    )
                    .map_err(|err| ToolError::Workspace(err.to_string()))?;
                    let rendered = format!(
                        "{}{}",
                        report
                            .unconfined
                            .as_ref()
                            .map(|reason| format!("unconfined: {reason}\n"))
                            .unwrap_or_default(),
                        crate::lsp::render_report(&report)
                    );
                    return Ok(ToolResult {
                        output: rendered,
                        log_handle: Some(format!(
                            "lsp-{}",
                            crate::types::revision_of(report.path.as_bytes())
                        )),
                        revision: None,
                    });
                }
                let command = optional_command(args, ctx, "cargo check --quiet")?;
                let shell = shell_program(sandbox.environment.is_some());
                let out = sandbox
                    .run_interruptible(
                        &ctx.root,
                        shell,
                        &["-c", command],
                        &[],
                        None,
                        "target",
                        run.and_then(|run| run.cancellation),
                    )
                    .map_err(ToolError::Workspace)?;
                if let Some(reason) = out.interrupted {
                    return Err(ToolError::Interrupted(reason));
                }
                let raw_stdout = String::from_utf8_lossy(&out.output.stdout);
                let raw_stderr = String::from_utf8_lossy(&out.output.stderr);
                let stdout =
                    truncate_head_tail(&raw_stdout, SHELL_STDOUT_HEAD, SHELL_STDOUT_TAIL, "");
                let stderr =
                    truncate_head_tail(&raw_stderr, SHELL_STDOUT_HEAD, SHELL_STDOUT_TAIL, "stderr");
                let digest_bytes = if out.output.stderr.is_empty() {
                    &out.output.stdout
                } else {
                    &out.output.stderr
                };
                Ok(ToolResult {
                    output: format!(
                        "{}exit {}\n{}{}",
                        out.notice(),
                        out.output.status.code().unwrap_or(-1),
                        stdout,
                        if stderr.trim().is_empty() {
                            String::new()
                        } else {
                            format!("\nstderr:\n{stderr}")
                        }
                    ),
                    log_handle: Some(format!(
                        "diagnostics-{}",
                        crate::types::revision_of(digest_bytes)
                    )),
                    revision: None,
                })
            }
            Self::Edit => {
                let path = Self::arg_str(args, "path")?;
                let creating = crate::policy::canonical_path(path)
                    && ctx
                        .root
                        .join(path)
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                let current = if creating {
                    if access
                        .as_ref()
                        .is_some_and(|policy| !policy.can_write(path))
                    {
                        return Err(ToolError::Denied(
                            "workspace policy denies file creation".into(),
                        ));
                    }
                    if args.get("old_string").is_some() || !args["after"].is_string() {
                        return Err(ToolError::BadArguments(format!("file not found: {path}. To create it, supply after without old_string.")));
                    }
                    String::new()
                } else {
                    let file = workspace_path(&ctx.root, path, access.as_ref(), true)?;
                    std::fs::read_to_string(file).map_err(|e| read_error(path, e))?
                };
                // Two edit styles: whole-file write (after) or exact snippet
                // replacement (old_string/new_string, [CC] semantics).
                let edited = if let Some(old) = args["old_string"].as_str() {
                    let new = args["new_string"].as_str().ok_or_else(|| {
                        ToolError::BadArguments(
                            "new_string is required when old_string is given".to_string(),
                        )
                    })?;
                    if old.is_empty() && !current.is_empty() {
                        return Err(ToolError::BadArguments(
                            "old_string must not be empty; omit old_string and pass after to replace the whole file"
                                .to_string(),
                        ));
                    }
                    let replace_all = args["replace_all"].as_bool().unwrap_or(false);
                    let match_positions: Vec<usize> =
                        current.match_indices(old).map(|(pos, _)| pos).collect();
                    let occurrences = match_positions.len();
                    if occurrences == 0 {
                        // Self-correction: show the closest matching line with
                        // its 1-based line number so the model can retry with
                        // exact text.
                        return Err(ToolError::Workspace(format!(
                            "old_string was not found in {path}. {}",
                            closest_line_hint(&current, old)
                        )));
                    }
                    if occurrences > 1 && !replace_all {
                        let line_numbers: Vec<usize> = match_positions
                            .iter()
                            .take(5)
                            .map(|&pos| current[..pos].bytes().filter(|&b| b == b'\n').count() + 1)
                            .collect();
                        let first_line = line_numbers[0];
                        let lines_summary = line_numbers
                            .iter()
                            .map(usize::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        let more = if occurrences > line_numbers.len() {
                            ", ..."
                        } else {
                            ""
                        };
                        return Err(ToolError::Workspace(format!(
                            "old_string matched {occurrences} times in {path}. Give more surrounding text or pass replace_all: true (first match near line {first_line}; lines {lines_summary}{more})"
                        )));
                    }
                    if replace_all {
                        current.replace(old, new)
                    } else {
                        current.replacen(old, new, 1)
                    }
                } else if let Some(after) = args["after"].as_str() {
                    after.to_string()
                } else {
                    return Err(ToolError::BadArguments(
                        "provide old_string/new_string or after".to_string(),
                    ));
                };
                let (formatted, format_notice) = formatter
                    .filter(|_| current != edited)
                    .map(|formatter| formatter.format(path, &edited))
                    .unwrap_or_default();
                let edited = formatted.unwrap_or(edited);
                if let Some(reason) = run
                    .and_then(|run| run.cancellation)
                    .and_then(|token| token.reason())
                {
                    return Err(ToolError::Interrupted(reason));
                }
                // Formatting uses a private copy. Snapshot only after it has
                // finished, and keep the original revision guard on the write.
                let delta = capture_tool(checkpoint, &ctx.root, self.name(), || {
                    if creating {
                        return ctx
                            .workspace
                            .create_file(&ctx.card_id, path, &ctx.owner, &edited)
                            .map_err(|e| ToolError::Workspace(e.to_string()));
                    }
                    ctx.workspace
                        .edit_from(
                            &ctx.card_id,
                            path,
                            &ctx.owner,
                            &edited,
                            Some(&crate::types::revision_of(current.as_bytes())),
                        )
                        .map_err(|e: AttributionError| ToolError::Workspace(e.to_string()))
                })?;
                if let Some(paths) = touched {
                    paths.insert(ctx.root.join(path));
                }
                // Sequential edits by the same owner stay valid: move the
                // claim's base to the content this card just recorded.
                let _ = ctx.workspace.rebase(path, &ctx.owner);
                // A bounded line diff with line numbers helps the model verify
                // the exact change (including duplicate, blank or moved lines).
                let diff = format_edit_diff(&current, &edited);
                Ok(ToolResult {
                    output: format!(
                        "recorded {} at revision {}\n{}{}",
                        delta.path,
                        delta.result_revision,
                        diff,
                        format_notice
                            .map(|notice| format!("\n{notice}"))
                            .unwrap_or_default()
                    ),
                    log_handle: None,
                    revision: Some(delta.result_revision),
                })
            }
            Self::ResourceAcquire
            | Self::ResourceWait
            | Self::ResourceRelease
            | Self::ResourceStatus => {
                let scope = sandbox.resources.as_ref().ok_or_else(|| {
                    ToolError::Workspace("Resource guard is not available.".into())
                })?;
                let raw = match self {
                    Self::ResourceAcquire => {
                        let request = crate::resource_guard::Request::parse(args)?;
                        scope
                            .acquire(
                                &request.resource,
                                request.exclusive,
                                request.max_hold_seconds,
                            )
                            .map(|v| json!(v))
                    }
                    Self::ResourceWait => scope
                        .wait_ticket(Self::arg_str(args, "ticket")?)
                        .map(|v| json!(v)),
                    Self::ResourceRelease => scope
                        .release(Self::arg_str(args, "ticket")?)
                        .map(|v| json!(v)),
                    Self::ResourceStatus => scope.status().map(|v| json!(v)),
                    _ => unreachable!(),
                }
                .map_err(|err| {
                    match run
                        .and_then(|run| run.cancellation)
                        .and_then(|token| token.reason())
                    {
                        Some(reason) if reason == err => ToolError::Interrupted(reason),
                        _ => ToolError::Workspace(err),
                    }
                })?;
                Ok(ToolResult {
                    output: raw.to_string(),
                    log_handle: None,
                    revision: None,
                })
            }
            Self::Shell | Self::ResourceRun => {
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
                let timeout_secs = args["timeout"].as_u64().unwrap_or(120).clamp(1, 900);
                #[cfg(target_os = "linux")]
                let terminal = terminal_scope(ctx, run, sandbox)
                    .filter(|_| {
                        !sandbox.trusted_worktree(&ctx.workspace.root)
                            && (sandbox.confined()
                                || sandbox.environment.is_none()
                                    && sandbox.terminal_policy_allows())
                    })
                    .map(|(state, project, agent, session)| {
                        crate::terminal::Terminal::open(
                            state,
                            project,
                            &agent,
                            session,
                            terminal_name(args)?,
                        )
                        .map_err(ToolError::Workspace)
                    })
                    .transpose()?;
                #[cfg(windows)]
                let terminal = terminal_scope(ctx, run, sandbox)
                    .filter(|_| sandbox.terminal_policy_allows())
                    .map(|(state, project, agent, session)| {
                        crate::terminal::Terminal::open(
                            state,
                            project,
                            &agent,
                            session,
                            terminal_name(args)?,
                        )
                        .map_err(ToolError::Workspace)
                    })
                    .transpose()?;
                #[cfg(target_os = "linux")]
                let run_overlay = run.and_then(|run| run.workstation);
                #[cfg(target_os = "linux")]
                let temporary_overlay = if run_overlay.is_none()
                    && !sandbox.trusted_worktree(&ctx.workspace.root)
                    && sandbox.confined()
                    // A workspace policy forbids extra host mounts, so the
                    // shell runs without a workstation overlay under it.
                    && !sandbox.settings.sandbox.workspace.requires_enforcement()
                {
                    terminal_scope(ctx, run, sandbox)
                        .map(|(state, project, agent, _)| {
                            crate::workstation::Workstation::open(
                                state,
                                project,
                                &agent,
                                &sandbox.settings.workstation,
                                true,
                            )?
                            .begin(sandbox, false)
                        })
                        .transpose()
                        .map_err(ToolError::Workspace)?
                } else {
                    None
                };
                let mut process = ManagedProcess::new(&ctx.workspace, &ctx.card_id, &ctx.owner)
                    .with_sandbox(sandbox.clone())
                    .with_cancellation(run.and_then(|run| run.cancellation))
                    .with_isolation(Isolation::Confined);
                if let Some(environment) = &sandbox.environment {
                    for (name, value) in environment.secret_env() {
                        process = process.with_secret_env(name, value.clone());
                    }
                }
                #[cfg(target_os = "linux")]
                {
                    process = process.with_terminal(
                        terminal.as_ref(),
                        command,
                        timeout_secs,
                        run_overlay.or(temporary_overlay.as_ref()),
                    );
                }
                #[cfg(windows)]
                {
                    process = process.with_terminal(terminal.as_ref(), command, timeout_secs);
                }
                for path in &allow {
                    process = process.allow_path(path);
                }
                if let Some(mapping) = args.get("secret_env") {
                    let run =
                        run.ok_or_else(|| ToolError::Workspace("secret store unavailable".into()))?;
                    let project = ctx
                        .services
                        .project
                        .as_deref()
                        .ok_or_else(|| ToolError::Workspace("no project".into()))?;
                    let mapping = mapping.as_object().ok_or_else(|| {
                        ToolError::BadArguments(
                            "secret_env must map environment names to stored secret names".into(),
                        )
                    })?;
                    for (env, name) in mapping {
                        if !is_env_name(env) || crate::sandbox::reserved_env(env) {
                            return Err(ToolError::BadArguments("invalid environment name".into()));
                        }
                        if sandbox
                            .environment
                            .as_ref()
                            .is_some_and(|environment| environment.secret_env().contains_key(env))
                        {
                            return Err(ToolError::BadArguments(
                                "Cannot replace an environment secret.".into(),
                            ));
                        }
                        let name = name
                            .as_str()
                            .filter(|name| is_secret_name(name))
                            .ok_or_else(|| {
                                ToolError::BadArguments("invalid stored secret name".into())
                            })?;
                        let value = run
                            .interaction
                            .controller
                            .secrets
                            .resolve_for_profile(project, name, ctx.services.profile.as_deref())
                            .map_err(ToolError::Workspace)?;
                        process = process.with_secret_env(env, value);
                    }
                }
                let docker = sandbox.environment.is_some();
                let duration = format!("{timeout_secs}s");
                let shell = shell_program(docker);
                let timeout_args = timeout_wrapper_args(docker, duration.as_str(), shell, command);
                let started = std::time::Instant::now();
                let (outcome, network_notice) = process
                    .run_with_network_notice(timeout_program(docker), &timeout_args)
                    .map_err(|e| {
                        let reason = run.and_then(|run| run.cancellation).and_then(|token| token.reason());
                        match reason {
                            Some(reason) if matches!(&e, AttributionError::Claim(crate::types::ClaimError::Io(message)) if message == reason) => ToolError::Interrupted(reason),
                            _ => ToolError::Workspace(process.redact_output(&e.to_string())),
                        }
                    })?;
                let elapsed = started.elapsed();
                #[cfg(target_os = "linux")]
                let merge_notice = temporary_overlay
                    .as_ref()
                    .map(|overlay| match overlay.finish() {
                        Ok(conflicts) if conflicts.is_empty() => String::new(),
                        Ok(conflicts) => format!(
                            "\n[workstation overlay conflicts: {}]",
                            conflicts.join(", ")
                        ),
                        Err(err) => format!("\n[workstation overlay not merged: {err}]"),
                    })
                    .unwrap_or_default();
                #[cfg(not(target_os = "linux"))]
                let merge_notice = "";
                let stdout =
                    truncate_head_tail(&outcome.stdout, SHELL_STDOUT_HEAD, SHELL_STDOUT_TAIL, "");
                let stderr = truncate_head_tail(
                    &outcome.stderr,
                    SHELL_STDERR_HEAD,
                    SHELL_STDERR_TAIL,
                    "stderr",
                );
                // Trial 18: a managed command whose writes the workspace policy
                // denied, and which applied nothing, gets immediate guidance
                // from the controller's structured outcome. Command stdout is
                // never consulted for this.
                let denied_notice = if outcome.applied_paths.is_empty() {
                    let denied = crate::denied_writes::reportable_denials(&outcome.denied_paths);
                    if denied.is_empty() {
                        String::new()
                    } else {
                        crate::denied_writes::guidance(&denied)
                    }
                } else {
                    String::new()
                };
                Ok(ToolResult {
                    output: format!(
                        "{}exit {} applied {:?} denied {:?}\n[sandbox network: {}]\n{}{}{}{}{}{}",
                        outcome
                            .unconfined
                            .as_ref()
                            .map(|reason| format!("unconfined: {reason}\n"))
                            .unwrap_or_default(),
                        outcome.exit_status,
                        outcome.applied_paths,
                        outcome.denied_paths,
                        network_notice,
                        stdout,
                        if stderr.trim().is_empty() {
                            String::new()
                        } else {
                            format!("\nstderr:\n{stderr}")
                        },
                        // Authoritative expiry: the permit decided, so report
                        // the guard stop and its recovery instead of the generic
                        // nudge, which would blind-retry the command.
                        if let Some(held) = outcome.resource_hold_expired {
                            resource_hold_guidance(held)
                        } else if outcome.exit_status == 124
                            && elapsed >= std::time::Duration::from_secs(timeout_secs)
                        {
                            format!(
                                "\n[command timed out after {timeout_secs}s; raise timeout (up to 900s) or narrow the command]"
                            )
                        } else if outcome.exit_status != 0 {
                            "\n[non-zero exit; inspect stderr and fix before retrying]".to_string()
                        } else {
                            String::new()
                        },
                        denied_notice,
                        merge_notice,
                        outcome.terminal_footer
                    ),
                    log_handle: Some(format!("shell-{}", outcome.revision)),
                    revision: Some(outcome.revision),
                })
            }
            Self::Terminal => {
                if sandbox.environment.is_some() {
                    return Err(ToolError::Workspace(
                        "Named terminal state is not available in Docker environments.".into(),
                    ));
                }
                #[cfg(any(target_os = "linux", windows))]
                {
                    let (state, project, agent, session) = terminal_scope(ctx, run, sandbox)
                        .ok_or_else(|| {
                            ToolError::Workspace(
                                "terminal state unavailable without a project and session".into(),
                            )
                        })?;
                    let output = crate::terminal::Terminal::manage(
                        state,
                        project,
                        &agent,
                        session,
                        terminal_name(args)?,
                        Self::arg_str(args, "action")?,
                    )
                    .map_err(ToolError::Workspace)?;
                    Ok(ToolResult {
                        output: output.to_string(),
                        log_handle: None,
                        revision: None,
                    })
                }
                #[cfg(not(any(target_os = "linux", windows)))]
                Err(ToolError::Workspace("terminal state requires Linux".into()))
            }
            Self::Tests => {
                let command = optional_command(args, ctx, "cargo test --quiet")?;
                let timeout_secs = args["timeout"].as_u64().unwrap_or(300).clamp(1, 900);
                let docker = sandbox.environment.is_some();
                let duration = format!("{timeout_secs}s");
                let shell = shell_program(docker);
                let timeout_args = timeout_wrapper_args(docker, duration.as_str(), shell, command);
                let started = std::time::Instant::now();
                let out = sandbox
                    .run_interruptible(
                        &ctx.root,
                        timeout_program(docker),
                        &timeout_args,
                        &[],
                        None,
                        "target",
                        run.and_then(|run| run.cancellation),
                    )
                    .map_err(ToolError::Workspace)?;
                let elapsed = started.elapsed();
                if let Some(reason) = out.interrupted {
                    return Err(ToolError::Interrupted(reason));
                }
                let exit_code = out.output.status.code().unwrap_or(-1);
                let raw_stdout = String::from_utf8_lossy(&out.output.stdout);
                let raw_stderr = String::from_utf8_lossy(&out.output.stderr);
                let stdout =
                    truncate_head_tail(&raw_stdout, SHELL_STDOUT_HEAD, SHELL_STDOUT_TAIL, "");
                let stderr =
                    truncate_head_tail(&raw_stderr, SHELL_STDERR_HEAD, SHELL_STDERR_TAIL, "stderr");
                let timeout_hint = if exit_code == 124
                    && elapsed >= std::time::Duration::from_secs(timeout_secs)
                {
                    format!(
                        "\n[command timed out after {timeout_secs}s; raise timeout (up to 900s) or narrow the command]"
                    )
                } else {
                    String::new()
                };
                Ok(ToolResult {
                    output: format!(
                        "{}exit {}\n{}\n{}{}",
                        out.notice(),
                        exit_code,
                        stdout,
                        stderr,
                        timeout_hint
                    ),
                    log_handle: Some(format!(
                        "tests-{}",
                        crate::types::revision_of(&out.output.stdout)
                    )),
                    revision: None,
                })
            }
            Self::GitStatus => self.git(sandbox, ctx, &["status", "--porcelain"], checkpoint),
            Self::GitDiff => self.git(
                sandbox,
                ctx,
                &["diff", "--no-ext-diff", "--no-textconv"],
                checkpoint,
            ),
            Self::WebFetch => {
                let allowlist = &sandbox.settings.sandbox.browser_allowlist;
                let destinations = match run {
                    Some(run) => run
                        .interaction
                        .controller
                        .browser
                        .destinations(allowlist)
                        .map_err(ToolError::Workspace)?,
                    // The legacy chat RunTool action uses the registry
                    // directly. It must not bypass the tool loop's host rules
                    // or the browser proxy's controller-address guard.
                    None if ctx.services.state_dir.is_some() => {
                        return Err(ToolError::EgressDenied(
                            "web_fetch requires the permission-checked tool loop".into(),
                        ));
                    }
                    None => crate::browser_proxy::Destinations {
                        allowlist: allowlist.clone(),
                        ..Default::default()
                    },
                };
                Ok(ToolResult {
                    output: crate::web_fetch::fetch(
                        args,
                        destinations,
                        redirect_policy,
                        run.and_then(|run| run.cancellation),
                        registry.preview_limit(),
                    )?,
                    log_handle: None,
                    revision: None,
                })
            }
            Self::WebLookup => {
                let query = Self::arg_str(args, "query")?;
                // Prefer a provider with native grounded search; both paths
                // need network egress, which the caller checked already.
                if let Some(store) = ctx.services.providers {
                    let allowlist = &sandbox.settings.sandbox.browser_allowlist;
                    let destinations = match run {
                        Some(run) => run
                            .interaction
                            .controller
                            .browser
                            .destinations(allowlist)
                            .map_err(ToolError::Workspace)?,
                        None => crate::browser_proxy::Destinations {
                            allowlist: allowlist.clone(),
                            ..Default::default()
                        },
                    };
                    if let Ok(provider) = crate::provider_capabilities::pick_provider(
                        store,
                        crate::provider_capabilities::Capability::Search,
                        None,
                    ) {
                        // Tell the operator when the configured target is
                        // blocked, rather than implying that no provider exists.
                        if let Some(endpoint) = provider.endpoint.as_deref() {
                            destinations
                                .check_url(endpoint)
                                .map_err(ToolError::Workspace)?;
                        }
                        let result = crate::provider_capabilities::provider_search_in(
                            store,
                            Some(&provider.id),
                            query,
                            Some(&destinations),
                            run.and_then(|r| r.spending).map(|spend| (spend, call_id)),
                        )?;
                        if result["error"].is_null() {
                            return Ok(ToolResult {
                                output: crate::provider_capabilities::render_search_result(&result),
                                log_handle: None,
                                revision: None,
                            });
                        }
                        return Err(ToolError::Workspace(format!(
                            "web_lookup provider error: {}",
                            result["error"]
                        )));
                    }
                }
                Err(ToolError::EgressDenied(
                    "web_lookup (no capable search provider configured; enable the web-search plugin or mark a Gemini provider capable)".to_string(),
                ))
            }
            Self::Question
            | Self::Render
            | Self::SecretRequest
            | Self::RootRequest
            | Self::Notify
            | Self::Browser => {
                let run = run.ok_or_else(|| {
                    ToolError::Workspace("operator tools require a controller run".into())
                })?;
                self.call_interaction(args, ctx, run, registry.preview_limit())
            }
            // Standalone registries still support legacy journal recovery.
            Self::AskOperator => {
                if let Some(run) = run {
                    return self.call_interaction(args, ctx, run, registry.preview_limit());
                }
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
                let board = ctx
                    .board
                    .as_ref()
                    .ok_or_else(|| ToolError::Workspace("no board".to_string()))?;
                let card_id = args["card_id"].as_str().unwrap_or("").trim();
                if card_id.is_empty() {
                    // No card named: list the current project's cards, which
                    // is what a model needs before it can name one.
                    let project = ctx.services.project.as_deref().ok_or_else(|| {
                        ToolError::BadArguments(
                            "card_id is required outside a project context".to_string(),
                        )
                    })?;
                    let status = match args.get("status").and_then(Value::as_str) {
                        None => None,
                        Some(name) => Some(
                            serde_json::from_value::<crate::board::CardStatus>(json!(name))
                                .map_err(|_| {
                                    ToolError::BadArguments(format!("unknown card status '{name}'"))
                                })?,
                        ),
                    };
                    let limit = args
                        .get("limit")
                        .and_then(Value::as_u64)
                        .unwrap_or(100)
                        .clamp(1, 500) as usize;
                    let cards = board
                        .cards(project)
                        .map_err(|e| ToolError::Workspace(e.to_string()))?;
                    let total = cards.len();
                    let matched: Vec<_> = cards
                        .into_iter()
                        .filter(|card| status.is_none_or(|wanted| card.status == wanted))
                        .collect();
                    let shown = matched.len().min(limit);
                    let mut output = format!("{shown} of {total} cards in project {project}");
                    if let Some(wanted) = status {
                        output.push_str(&format!(" with status {wanted:?}"));
                    }
                    output.push_str(":\n");
                    for card in matched.iter().take(shown) {
                        output.push_str(&format!(
                            "{} {:?} priority {} {}\n",
                            card.id, card.status, card.priority, card.title
                        ));
                    }
                    if matched.len() > limit {
                        output.push_str(&format!(
                            "...{} more cards are not shown; narrow the filter or raise limit.\n",
                            matched.len() - limit
                        ));
                    }
                    return Ok(ToolResult {
                        output,
                        log_handle: None,
                        revision: None,
                    });
                }
                let project = ctx.services.project.as_deref().ok_or_else(|| {
                    ToolError::EgressDenied("board_inspect requires a project scope".into())
                })?;
                let card = board
                    .inspect_for_agent(project, card_id)
                    .map_err(|e| ToolError::Workspace(e.to_string()))?;
                Ok(ToolResult {
                    output: card.to_string(),
                    log_handle: None,
                    revision: None,
                })
            }
            Self::AgentMessage => {
                if args.get("project").is_some() || args.get("worker").is_some() {
                    return Err(ToolError::Denied(
                        "messaging project and sender are set by the controller".into(),
                    ));
                }
                let messaging = ctx
                    .services
                    .messaging
                    .as_ref()
                    .ok_or_else(|| ToolError::Workspace("no messaging service".to_string()))?;
                let project = ctx
                    .services
                    .project
                    .as_deref()
                    .ok_or_else(|| ToolError::Workspace("no messaging project".into()))?;
                let tool: crate::messaging::MessagingTool =
                    serde_json::from_value(args.get("tool").cloned().ok_or_else(|| {
                        ToolError::BadArguments("missing 'tool' object".to_string())
                    })?)
                    .map_err(|e| ToolError::BadArguments(e.to_string()))?;
                use crate::messaging::{Channel, MessagingTool};
                if let MessagingTool::Join { channel } | MessagingTool::Post { channel, .. } = &tool
                {
                    if let Channel::Feature(card) = channel {
                        // A chat session is not a card, even though its tool
                        // context uses a synthetic workspace card ID.
                        let card_id =
                            run.map_or(Some(ctx.card_id.as_str()), |run| run.interaction.card_id);
                        if card_id != Some(card.as_str()) {
                            return Err(ToolError::Denied(
                                "feature channel must be the caller's card".into(),
                            ));
                        }
                    }
                }
                let card = run
                    .and_then(|run| run.interaction.card_id)
                    .or_else(|| run.is_none().then_some(ctx.card_id.as_str()));
                let session = run.and_then(|run| run.interaction.session_id).or_else(|| {
                    ctx.services
                        .attachment_scope
                        .as_ref()
                        .map(|(_, id)| id.as_str())
                        .filter(|id| !id.starts_with("chat:"))
                });
                let identity = messaging
                    .worker(project, &ctx.owner)
                    .map_err(messaging_error)?
                    .scoped(card, session);
                let event = |id, direction, paths: Option<&Value>| {
                    let Some(run) = run else { return };
                    let sessions = &run.interaction.controller.sessions;
                    let session = session.map(str::to_owned).or_else(|| {
                        let parent = run.chat_session?;
                        sessions
                            .ensure_chat(
                                parent,
                                &ctx.owner,
                                project,
                                run.chat_input,
                                run.chat_attachments,
                                ctx.services
                                    .profile
                                    .as_deref()
                                    .map_or(crate::profiles::GENERAL, |p| &p.id),
                            )
                            .ok()
                            .map(|session| session.id)
                    });
                    let scope = crate::messaging::Address {
                        project,
                        card,
                        session: session.as_deref(),
                        channel: None,
                    };
                    let Ok(message) = messaging.observe(scope, id) else {
                        return;
                    };
                    let data = message.transcript_event(direction, paths);
                    if let Some(id) = session.as_deref() {
                        let _ = sessions.append(id, "message", &data.to_string());
                    }
                    if let Some(observer) = run.observer {
                        observer(crate::chat_model::ChatEvent::Message(data));
                    }
                };
                let result = match tool {
                    MessagingTool::Send {
                        recipient,
                        mut recipients,
                        body,
                        files,
                    } => {
                        recipients.extend(recipient);
                        let controller = run.map(|run| run.interaction.controller);
                        for recipient in &recipients {
                            let registered = identity
                                .registered(recipient)
                                .map_err(ToolError::Workspace)?;
                            let known = registered
                                || recipient == "operator"
                                || if let Some(controller) = controller {
                                    let registry = &controller.agents;
                                    registry
                                        .resolve(recipient, project)
                                        .map_err(ToolError::Workspace)?
                                        .is_some()
                                        || registry.global().map_err(ToolError::Workspace)?.name
                                            == *recipient
                                } else {
                                    false
                                };
                            if !known || *recipient == ctx.owner {
                                return Err(ToolError::Denied(
                                    "send requires another agent in the caller's project or the operator".into(),
                                ));
                            }
                        }
                        let mut upload = messaging
                            .upload(&sandbox.settings.transfers)
                            .map_err(ToolError::Workspace)?;
                        if !files.is_empty() {
                            #[cfg(target_os = "linux")]
                            {
                                // Ad hoc chats without a checkout share a scratch
                                // directory. Do not treat it as a transfer source.
                                let is_chat =
                                    card.is_none() || ctx.services.attachment_scope.is_some();
                                let has_checkout = !is_chat
                                    || ctx
                                        .board
                                        .as_ref()
                                        .map(|board| board.project(project))
                                        .transpose()
                                        .map_err(|err| ToolError::Workspace(err.to_string()))?
                                        .is_some_and(|project| project.directory.is_some());
                                let worktree = has_checkout.then_some(ctx.root.as_path());
                                if let Some(worktree) = worktree {
                                    sandbox
                                        .assert_root(worktree)
                                        .map_err(ToolError::Workspace)?;
                                }
                                let station = messaging_workstation(sandbox, project, &ctx.owner)
                                    .map_err(ToolError::Workspace)?;
                                for path in files {
                                    let (name, file) = station
                                        .open_transfer_source(worktree, &path)
                                        .map_err(ToolError::Workspace)?;
                                    upload.add(&name, file).map_err(ToolError::Workspace)?;
                                }
                            }
                            #[cfg(not(target_os = "linux"))]
                            return Err(ToolError::Workspace(
                                "transfer workstations require Linux".into(),
                            ));
                        }
                        let id = messaging
                            .send(
                                crate::messaging::Address {
                                    project,
                                    card,
                                    session,
                                    channel: card,
                                },
                                &ctx.owner,
                                crate::messaging::SenderKind::Agent,
                                &recipients.iter().map(String::as_str).collect::<Vec<_>>(),
                                &body,
                                &upload,
                                None,
                            )
                            .map_err(ToolError::Workspace)?;
                        event(id, "sent", None);
                        json!(id)
                    }
                    MessagingTool::Read { id, limit } => read_agent_messages(
                        &identity,
                        sandbox,
                        project,
                        &ctx.owner,
                        id,
                        limit,
                        |id, paths| event(id, "received", paths),
                    )
                    .map_err(ToolError::Workspace)?,
                    MessagingTool::Unread { limit } => read_agent_messages(
                        &identity,
                        sandbox,
                        project,
                        &ctx.owner,
                        None,
                        limit,
                        |id, paths| event(id, "received", paths),
                    )
                    .map_err(ToolError::Workspace)?,
                    send @ (MessagingTool::Ask { .. }
                    | MessagingTool::Post { .. }
                    | MessagingTool::Process { .. }) => {
                        let result = identity.call(send).map_err(messaging_error)?;
                        if let Some(id) = result.as_i64() {
                            event(id, "sent", None);
                        }
                        result
                    }
                    other => identity.call(other).map_err(messaging_error)?,
                };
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
            Self::Memory => call_memory(args, ctx),
            Self::Dream => call_dream(args, ctx),
            Self::EventMemoryDescribe
            | Self::EventMemorySearch
            | Self::EventMemoryRead
            | Self::EventMemoryQuery => call_event_memory(self, args, ctx),
            Self::ContextView | Self::ContextEdit => Err(ToolError::EgressDenied(
                "Context tools need an active model loop.".into(),
            )),
            Self::SkillManage => call_skill_manage(args, ctx),
            Self::SkillsList => call_skills_list(ctx),
            Self::SkillView => call_skill_view(args, ctx),
            Self::Schedule => call_schedule(args, ctx, run.map(|run| run.interaction.controller)),
            Self::Mcp => call_mcp(args, ctx, sandbox, run.and_then(|run| run.cancellation)),
            Self::Ast => call_ast(args, ctx, sandbox, checkpoint, access.as_ref()),
            Self::WebSearch => call_web_search(args, ctx, run.and_then(|run| run.cancellation)),
            Self::PluginSettings => call_plugin_settings(args, ctx),
            Self::ProviderModelsList => call_provider_models_list(args, ctx),
            Self::ProviderSearch => call_provider_capability(
                args,
                ctx,
                crate::provider_capabilities::Capability::Search,
                run.and_then(|r| r.spending).map(|spend| (spend, call_id)),
                access.as_ref(),
                run.is_some_and(|r| r.plan_read_only),
            ),
            Self::ProviderImageGenerate => call_provider_capability(
                args,
                ctx,
                crate::provider_capabilities::Capability::ImageGenerate,
                run.and_then(|r| r.spending).map(|spend| (spend, call_id)),
                access.as_ref(),
                run.is_some_and(|r| r.plan_read_only),
            ),
            Self::ProviderImageEdit => call_provider_capability(
                args,
                ctx,
                crate::provider_capabilities::Capability::ImageEdit,
                run.and_then(|r| r.spending).map(|spend| (spend, call_id)),
                access.as_ref(),
                run.is_some_and(|r| r.plan_read_only),
            ),
            Self::AgentsList => crate::state_tools::agents_list(state_controller(run)?, args, ctx),
            Self::AgentShow => crate::state_tools::agent_show(state_controller(run)?, args, ctx),
            Self::ToolCatalog => {
                let run = run.ok_or_else(|| {
                    ToolError::EgressDenied(
                        "Controller state read tools require a permission-checked run".into(),
                    )
                })?;
                crate::state_tools::tool_catalog(
                    run.interaction.controller,
                    args,
                    ctx,
                    run.tool_allow,
                )
            }
            Self::SettingsShow => crate::state_tools::settings_show(
                args,
                ctx,
                run.map(|run| run.interaction.controller.dir.as_path())
                    .or(ctx.services.state_dir.as_deref()),
            ),
            Self::ProfilesList => {
                crate::state_tools::profiles_list(state_controller(run)?, args, ctx)
            }
            Self::ProfileShow => {
                crate::state_tools::profile_show(state_controller(run)?, args, ctx)
            }
            Self::PermissionsShow => {
                crate::state_tools::permissions_show(state_controller(run)?, args, ctx)
            }
            Self::UsageShow => crate::state_tools::usage_show(state_controller(run)?, args, ctx),
            Self::RecipesList => {
                crate::state_tools::recipes_list(state_controller(run)?, args, ctx)
            }
            Self::ProvidersList => crate::state_tools::providers_list(args, ctx),
            Self::ProviderTest => crate::state_tools::provider_test(state_controller(run)?, args),
            Self::CardTranscriptRead => {
                crate::state_tools::card_transcript_read(state_controller(run)?, args, ctx)
            }
            Self::MemorySearch => crate::state_tools::memory_search(args, ctx),
            Self::HandbookSearch => {
                crate::experiments::handbook::agent_search(state_controller(run)?, ctx, args)
            }
            Self::DocsList => crate::docs_cache::tools::docs_list(
                args,
                ctx.services.docs.as_deref(),
                ctx.services.secrets.as_deref(),
            ),
            Self::DocsSearch => crate::docs_cache::tools::docs_search(
                args,
                ctx.services.docs.as_deref(),
                ctx.services.secrets.as_deref(),
                run.and_then(|run| run.spending),
                registry.preview_limit(),
            ),
            Self::DocsRead => crate::docs_cache::tools::docs_read(
                args,
                ctx.services.docs.as_deref(),
                ctx.services.secrets.as_deref(),
                registry.preview_limit(),
            ),
            Self::DocsAdd => crate::docs_cache::tools::docs_add(args, ctx.services.docs.as_deref()),
            Self::DocsRefresh => {
                crate::docs_cache::tools::docs_refresh(args, ctx.services.docs.as_deref())
            }
        }
    }
}

/// Controller-backed read tools need the permission-checked tool loop.
fn state_controller<'a, 'b>(
    run: Option<&'a ToolRun<'b>>,
) -> Result<&'b crate::controller::Controller, ToolError> {
    match run {
        Some(run) => Ok(run.interaction.controller),
        None => Err(ToolError::EgressDenied(
            "Controller state read tools require a permission-checked run".into(),
        )),
    }
}

/// A mailbox failure is terminal only when it is a refusal of the caller's
/// identity or scope; database and decode errors stay retryable.
fn messaging_error(error: String) -> ToolError {
    if crate::messaging::is_denial(&error) {
        ToolError::Denied(error)
    } else {
        ToolError::Workspace(error)
    }
}

#[cfg(target_os = "linux")]
fn messaging_workstation(
    sandbox: &Sandbox,
    project: &str,
    agent: &str,
) -> Result<crate::workstation::Workstation, String> {
    crate::workstation::Workstation::open(
        sandbox.state_dir.as_deref().ok_or("no workstation state")?,
        project,
        agent,
        &sandbox.settings.workstation,
        true,
    )
}

fn read_agent_messages(
    worker: &crate::messaging::Worker<'_>,
    _sandbox: &Sandbox,
    _project: &str,
    _agent: &str,
    id: Option<i64>,
    limit: u32,
    mut record: impl FnMut(i64, Option<&Value>),
) -> Result<Value, String> {
    let mut out = Vec::new();
    for item in worker.read_messages(id, limit)? {
        let mut value = json!(item);
        if !item.message.files.is_empty() {
            #[cfg(target_os = "linux")]
            {
                let station = messaging_workstation(_sandbox, _project, _agent)?;
                let paths = worker.deliver(item.message.id, &item.message.files, &station)?;
                value["delivered_paths"] = json!(paths);
            }
            #[cfg(not(target_os = "linux"))]
            return Err("transfer workstations require Linux".into());
        }
        worker.mark_read(item.message.id)?;
        record(item.message.id, value.get("delivered_paths"));
        out.push(value);
    }
    Ok(json!(out))
}

#[cfg(any(target_os = "linux", windows))]
fn terminal_name(args: &Value) -> Result<&str, ToolError> {
    match args.get("terminal") {
        None => Ok(crate::terminal::DEFAULT),
        Some(value) => value
            .as_str()
            .ok_or_else(|| ToolError::BadArguments("terminal must be a name".into())),
    }
}

#[cfg(any(target_os = "linux", windows))]
fn terminal_scope<'a>(
    ctx: &'a ToolContext<'_>,
    run: Option<&'a ToolRun<'_>>,
    sandbox: &'a Sandbox,
) -> Option<(&'a Path, &'a str, std::borrow::Cow<'a, str>, &'a str)> {
    let state = sandbox.state_dir.as_deref()?;
    let project = ctx.services.project.as_deref()?;
    let agent = run
        .map(|run| run.agent)
        .or(ctx.services.agent.as_deref())
        .unwrap_or(&ctx.owner);
    let agent = ctx.services.profile.as_deref().map_or_else(
        || std::borrow::Cow::Borrowed(agent),
        |p| p.workstation_agent(agent),
    );
    let session = run
        .and_then(|run| run.interaction.session_id)
        .or_else(|| {
            ctx.services
                .attachment_scope
                .as_ref()
                .map(|(_, session)| session.as_str())
        })
        .unwrap_or(&ctx.card_id);
    Some((state, project, agent, session))
}

#[derive(serde::Deserialize, serde::Serialize)]
struct QuestionInput {
    question: String,
    header: String,
    options: Vec<QuestionOption>,
    #[serde(default, skip_serializing_if = "is_false")]
    multiple: bool,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct QuestionOption {
    label: String,
    description: String,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl QuestionInput {
    fn valid(&self) -> bool {
        !self.question.trim().is_empty()
            && self.question.len() <= 4000
            && !self.header.trim().is_empty()
            && self.header.chars().count() <= 30
            && self.options.len() <= 20
            && self.options.iter().enumerate().all(|(index, option)| {
                !option.label.trim().is_empty()
                    && option.label.len() <= 100
                    && option.description.len() <= 1000
                    && !self.options[..index]
                        .iter()
                        .any(|prior| prior.label == option.label)
            })
    }
}

pub(crate) fn is_env_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && value.len() <= 128
}

pub(crate) fn is_secret_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn required_text<'a>(args: &'a Value, key: &str, max: usize) -> Result<&'a str, ToolError> {
    args[key]
        .as_str()
        .filter(|value| !value.trim().is_empty() && value.chars().count() <= max)
        .ok_or_else(|| ToolError::BadArguments(format!("{key} must be text, 1-{max} characters")))
}

/// Reject invisible Unicode and control characters that could carry hidden
/// instructions. This is a guard, not a general-purpose injection detector.
pub(crate) fn scan_content(text: &str) -> Result<(), ToolError> {
    if text.chars().any(|ch| {
        ch.is_control() && !matches!(ch, '\n' | '\t')
            || matches!(ch as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF)
    }) {
        return Err(ToolError::BadArguments(
            "content contains invisible or control characters".to_string(),
        ));
    }
    Ok(())
}

fn string_arg<'a>(value: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::BadArguments(format!("missing string '{key}'")))
}

fn read_error(path: &str, err: std::io::Error) -> ToolError {
    match err.kind() {
        std::io::ErrorKind::NotFound => ToolError::BadArguments(format!(
            "file not found: {path}. Use glob to locate the file."
        )),
        std::io::ErrorKind::InvalidData => ToolError::BadArguments(format!(
            "cannot read {path}: file is binary or not valid UTF-8"
        )),
        std::io::ErrorKind::IsADirectory => {
            ToolError::BadArguments(format!("{path} is a directory. Use glob to list files."))
        }
        _ => ToolError::Io(format!("read {path}: {err}")),
    }
}

fn workspace_path(
    root: &Path,
    relative: &str,
    access: Option<&crate::sandbox::WorkspaceAccess>,
    write: bool,
) -> Result<PathBuf, ToolError> {
    let path = Path::new(relative);
    if !crate::policy::canonical_path(relative) {
        return Err(ToolError::BadArguments(
            "path must be relative to the workspace".into(),
        ));
    }
    let root = root
        .canonicalize()
        .map_err(|err| ToolError::Io(err.to_string()))?;
    let file = root.join(path).canonicalize().map_err(|err| {
        if !write && access.is_none_or(|policy| policy.can_read(relative)) {
            read_error(relative, err)
        } else {
            ToolError::Io(format!("read {relative}: {err}"))
        }
    })?;
    if file != root.join(path) {
        return Err(ToolError::BadArguments("path escapes the workspace".into()));
    }
    if file.is_dir() {
        return Err(ToolError::BadArguments(format!(
            "{relative} is a directory. Use glob to list files."
        )));
    }
    if !file.is_file() {
        return Err(ToolError::BadArguments("path escapes the workspace".into()));
    }
    // Under a Managed workspace policy the allowlists narrow this root:
    // a denied path stays denied even though it is inside the root.
    if let Some(access) = access {
        let permitted = if write {
            access.can_write(relative)
        } else {
            access.can_read(relative)
        };
        if !permitted {
            return Err(ToolError::Workspace(format!(
                "path '{relative}' is denied by the workspace policy"
            )));
        }
    }
    Ok(file)
}

const READ_SCAN_LIMIT: u64 = 16 * 1024 * 1024;

fn is_symbol_definition(trimmed: &str) -> bool {
    let mut rest = trimmed;
    loop {
        if let Some(after) = rest.strip_prefix("pub ") {
            rest = after.trim_start();
        } else if let Some(after) = rest.strip_prefix("pub(") {
            let Some((_, tail)) = after.split_once(')') else {
                break;
            };
            if tail.is_empty() || !tail.starts_with(char::is_whitespace) {
                break;
            }
            rest = tail.trim_start();
        } else if let Some(after) = rest.strip_prefix("async ") {
            rest = after.trim_start();
        } else if let Some(after) = rest.strip_prefix("unsafe ") {
            rest = after.trim_start();
        } else if let Some(after) = rest.strip_prefix("export ") {
            rest = after.trim_start();
        } else {
            break;
        }
    }
    [
        "fn ",
        "struct ",
        "enum ",
        "trait ",
        "impl ",
        "type ",
        "const ",
        "def ",
        "class ",
        "function ",
        "interface ",
    ]
    .iter()
    .any(|prefix| rest.starts_with(prefix))
}

fn append_preview_line(page_buf: &mut String, page_full: &mut bool, raw_line: &str, cap: usize) {
    if *page_full || page_buf.len() >= cap {
        *page_full = true;
        return;
    }
    let remaining = cap - page_buf.len();
    let take = raw_line.floor_char_boundary(raw_line.len().min(remaining));
    page_buf.push_str(&raw_line[..take]);
    if take < raw_line.len() {
        *page_full = true;
    }
}

fn read_line_window(
    file: File,
    path: &str,
    args: &Value,
    cap: usize,
    model_preview: Option<&mut Option<String>>,
) -> Result<ToolResult, ToolError> {
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader};

    let file_len = file.metadata().map_err(|e| read_error(path, e))?.len();
    if file_len > READ_SCAN_LIMIT {
        return Err(ToolError::BadArguments(format!(
            "{path} is {file_len} bytes (over the {READ_SCAN_LIMIT} byte line-read limit). Use byte_offset and max_bytes to read it in pages."
        )));
    }
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"]
        .as_u64()
        .map(|value| value.clamp(1, 2000) as usize)
        .unwrap_or(2000);
    let window_end = offset.saturating_add(limit);

    let mut reader = BufReader::new(file);
    let mut raw = Vec::new();
    let mut hasher = Sha256::new();
    let mut scanned_bytes = 0u64;
    let mut total = 0usize;
    let mut selected = 0usize;
    let mut out = String::new();
    let mut page_start = 0u64;
    let mut page_buf = String::new();
    let mut page_full = false;
    let wants_preview = model_preview.is_some();

    loop {
        let line_start = scanned_bytes;
        raw.clear();
        let mut has_bytes = false;
        loop {
            let buf = reader.fill_buf().map_err(|e| read_error(path, e))?;
            if buf.is_empty() {
                break;
            }
            let newline = buf.iter().position(|&b| b == b'\n');
            let take = newline.map_or(buf.len(), |pos| pos + 1);
            scanned_bytes = scanned_bytes.saturating_add(take as u64);
            if scanned_bytes > READ_SCAN_LIMIT {
                return Err(ToolError::BadArguments(format!(
                    "{path} exceeds the {READ_SCAN_LIMIT} byte line-read limit. Use byte_offset and max_bytes to read it in pages."
                )));
            }
            let chunk = &buf[..take];
            hasher.update(chunk);
            raw.extend_from_slice(chunk);
            reader.consume(take);
            has_bytes = true;
            if newline.is_some() {
                break;
            }
        }
        if !has_bytes {
            break;
        }
        let raw_line = std::str::from_utf8(&raw)
            .map_err(|_| read_error(path, std::io::ErrorKind::InvalidData.into()))?;
        let line = raw_line
            .strip_suffix('\n')
            .map_or(raw_line, |s| s.strip_suffix('\r').unwrap_or(s));
        if total == offset {
            page_start = line_start;
        }
        if total >= offset && total < window_end {
            out.push_str(&format!("{:>6}\t{}\n", total + 1, line));
            selected += 1;
            if wants_preview {
                append_preview_line(&mut page_buf, &mut page_full, raw_line, cap);
            }
        }
        total += 1;
    }

    let start = offset.min(total);
    let end = start + selected;
    if out.is_empty() {
        out.push_str(&format!(
            "{path} has {total} lines; nothing at offset {start}\n"
        ));
    } else if end < total {
        out.push_str(&format!(
            "[{start}-{end} of {total} lines] continue with offset {end}\n"
        ));
    } else {
        out.push_str(&format!("[{start}-{end} of {total} lines] (end of file)\n"));
    }
    if let Some(preview) = model_preview {
        if crate::tool_text::model("read", &out).len() > cap {
            *preview = format_byte_page(path, &page_buf, page_start, scanned_bytes, cap).ok();
        }
    }
    let digest = hasher.finalize();
    let mut revision = String::with_capacity(64);
    for byte in digest.iter() {
        revision.push_str(&format!("{byte:02x}"));
    }
    Ok(ToolResult {
        output: out,
        log_handle: None,
        revision: Some(revision),
    })
}

fn byte_page(
    mut file: File,
    path: &str,
    args: &Value,
    preview_limit: usize,
) -> Result<ToolResult, ToolError> {
    let number = |name, default| {
        args.get(name).map_or(Ok(default), |arg| {
            arg.as_u64().ok_or_else(|| {
                ToolError::BadArguments(format!("{name} must be a nonnegative integer"))
            })
        })
    };
    if args.get("offset").is_some() || args.get("limit").is_some() {
        return Err(ToolError::BadArguments(
            "use either byte paging or line paging, not both".into(),
        ));
    }
    let io_error = |err| ToolError::Io(format!("read bytes: {err}"));
    let total = file.metadata().map_err(io_error)?.len();
    let offset = number("byte_offset", 0)?.min(total);
    let requested = number("max_bytes", 16 * 1024)?.clamp(4, 48 * 1024) as usize;
    let maximum = requested.min(preview_limit);
    // Back up at most three bytes when an initial offset points inside a
    // UTF-8 character. Continuation offsets already land on a boundary.
    let base = offset.saturating_sub(3);
    file.seek(SeekFrom::Start(base)).map_err(io_error)?;
    let mut buf = Vec::new();
    file.take((maximum + 7) as u64)
        .read_to_end(&mut buf)
        .map_err(io_error)?;
    let mut start = ((offset - base) as usize).min(buf.len());
    let continuation = |index| buf.get(index).is_some_and(|byte| byte & 0xc0 == 0x80);
    while start > 0 && continuation(start) {
        start -= 1;
    }
    let mut end = (start + maximum).min(buf.len());
    while end > start && continuation(end) {
        end -= 1;
    }
    let text = std::str::from_utf8(&buf[start..end]).map_err(|_| {
        ToolError::BadArguments("byte range is not valid UTF-8 (file may be binary)".into())
    })?;
    Ok(ToolResult {
        output: format_byte_page(path, text, base + start as u64, total, preview_limit)?,
        log_handle: None,
        revision: None,
    })
}

pub(crate) fn builtin_needs_network(name: &str) -> bool {
    Builtin::from_name(name).is_some_and(Builtin::needs_network)
}

#[derive(Debug, Clone)]
pub struct ToolRegistry {
    known: HashMap<String, Builtin>,
    grep_files: Arc<crate::grep::Files>,
    model_preview_limit: Arc<AtomicUsize>,
    save_grep: bool,
    #[cfg(test)]
    panic_on: Option<&'static str>,
}

impl ToolRegistry {
    pub fn builtins() -> Self {
        Self::for_platform(Default::default())
    }

    pub fn for_platform(platform: crate::platform::PlatformCapabilities) -> Self {
        let known = Builtin::all()
            .into_iter()
            .filter(|tool| platform.allows_tool(tool.name()))
            .map(|b| (b.name().to_string(), b))
            .collect();
        Self {
            known,
            grep_files: Default::default(),
            model_preview_limit: Arc::new(AtomicUsize::new(48 * 1024)),
            save_grep: true,
            #[cfg(test)]
            panic_on: None,
        }
    }

    pub(crate) fn for_run(&self) -> Self {
        Self {
            grep_files: Default::default(),
            model_preview_limit: Arc::new(AtomicUsize::new(48 * 1024)),
            ..self.clone()
        }
    }

    pub(crate) fn without_grep_artifacts(mut self) -> Self {
        self.save_grep = false;
        self
    }
    pub(crate) fn set_preview_limit(&self, limit: usize) {
        self.model_preview_limit.store(limit, Ordering::Relaxed);
    }

    fn preview_limit(&self) -> usize {
        self.model_preview_limit.load(Ordering::Relaxed)
    }

    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.known.keys().map(String::as_str).collect();
        names.sort();
        names
    }

    pub(crate) fn may_write_workspace(&self, name: &str, args: &Value) -> bool {
        self.known
            .get(name)
            .is_some_and(|tool| tool.may_write_workspace(args))
    }

    pub fn call(
        &self,
        name: &str,
        args: &Value,
        ctx: &ToolContext,
        egress: &ToolEgress,
    ) -> Result<ToolResult, ToolError> {
        self.call_in_run(name, args, ctx, egress, None, None, None, None, "", None)
    }

    pub(crate) fn call_in_run(
        &self,
        name: &str,
        args: &Value,
        ctx: &ToolContext,
        egress: &ToolEgress,
        run: Option<&ToolRun<'_>>,
        checkpoint: Option<DeferredCheckpoint<'_>>,
        touched: Option<&mut std::collections::BTreeSet<PathBuf>>,
        redirect_policy: Option<&crate::web_fetch::RedirectPolicy<'_>>,
        call_id: &str,
        model_preview: Option<&mut Option<String>>,
    ) -> Result<ToolResult, ToolError> {
        // The undo snapshot is its own argument: whether a tool needs a run
        // (permissions, waits) must not decide whether it can be undone.
        self.call_deferred(
            name,
            args,
            ctx,
            egress,
            run,
            touched,
            redirect_policy,
            call_id,
            model_preview,
            checkpoint,
        )
    }

    /// A caller without a run (a custom command) defers its own undo snapshot.
    pub(crate) fn call_with_checkpoint(
        &self,
        name: &str,
        args: &Value,
        ctx: &ToolContext<'_>,
        egress: &ToolEgress,
        call_id: &str,
        checkpoint: Option<DeferredCheckpoint<'_>>,
    ) -> Result<ToolResult, ToolError> {
        self.call_deferred(
            name, args, ctx, egress, None, None, None, call_id, None, checkpoint,
        )
    }

    fn call_deferred(
        &self,
        name: &str,
        args: &Value,
        ctx: &ToolContext,
        egress: &ToolEgress,
        run: Option<&ToolRun<'_>>,
        touched: Option<&mut std::collections::BTreeSet<PathBuf>>,
        redirect_policy: Option<&crate::web_fetch::RedirectPolicy<'_>>,
        call_id: &str,
        model_preview: Option<&mut Option<String>>,
        checkpoint: Option<DeferredCheckpoint<'_>>,
    ) -> Result<ToolResult, ToolError> {
        use crate::tool_call_policy as policy;
        if args.get("_raw").is_some() {
            return Err(ToolError::BadArguments(format!(
                "invalid JSON in arguments for {name}: could not parse as a JSON object. Resend valid JSON object arguments matching the tool schema."
            )));
        }
        let args = &*crate::tool_args::normalize(name, args);
        policy::registry_gate(name, args, ctx, run)?;
        #[cfg(test)]
        if self.panic_on == Some(name) {
            panic!("injected tool panic");
        }
        if crate::editor_chat::TOOLS.contains(&name) {
            let run = run.expect("editor run checked by policy");
            return run
                .editor
                .expect("editor checked by policy")
                .call(name, args, call_id, run);
        }
        let plan_read_only = run.is_some_and(|run| run.plan_read_only);
        let (mut settings, fmt) = match (&ctx.board, &ctx.services.project) {
            (Some(board), Some(project)) => match board.project_configuration(project) {
                Ok((_, settings, fmt)) => (settings, Some((fmt, &board.formatter_notices))),
                Err(crate::board::BoardError::NotFound(_))
                    if run.is_none() && ctx.services.state_dir.is_none() =>
                {
                    Default::default()
                }
                Err(err) => return Err(ToolError::Workspace(err.to_string())),
            },
            _ => Default::default(),
        };
        settings.offline |= egress.policy == NetworkPolicy::Offline;
        settings.local_only |= egress.policy == NetworkPolicy::LocalOnly;
        if let Some(profile) = &ctx.services.profile {
            profile.restrict_sandbox(&mut settings);
        }
        let Some(builtin) = self.known.get(name).copied() else {
            if let Some(store) = ctx
                .services
                .plugins
                .as_ref()
                .filter(|_| name.starts_with("plugin_"))
            {
                if let Some(reg) = store
                    .tool_registrations(ctx.services.project.as_deref())
                    .map_err(|err| ToolError::Workspace(err.to_string()))?
                    .into_iter()
                    .find(|reg| reg.dispatch_name() == name)
                {
                    policy::check_assignment(run, name, args, false, true)?;
                    let result = store
                        .call_with_http(
                            &reg.plugin_id,
                            &reg.name,
                            args,
                            run.and_then(|r| r.cancellation),
                            policy::plugin_execution_http(&settings),
                            Some(ctx.services.project.as_deref()),
                        )
                        .map_err(|err| ToolError::Workspace(err.to_string()))?;
                    return Ok(ToolResult {
                        output: format!("{PLUGIN_OUTPUT_PREFIX}{result}"),
                        log_handle: None,
                        revision: None,
                    });
                }
            }
            return Err(ToolError::Missing(format!(
                "{name} (available: {})",
                self.names()
                    .into_iter()
                    .filter(|name| !crate::working_context::is_tool(name))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        };
        policy::check_builtin_egress(name, builtin.needs_network(), plan_read_only, &settings)?;
        if builtin == Builtin::Delegate {
            let run = run.ok_or_else(|| {
                ToolError::EgressDenied("delegate requires the permission-checked tool loop".into())
            })?;
            return crate::delegation::call(ctx, run, args);
        }
        policy::check_assignment(run, name, args, builtin.may_write_workspace(args), false)?;
        if builtin == Builtin::ResourceRun {
            policy::check_assignment(run, "managed_shell", args, true, false)?;
        }
        // An SSH card run executes its workspace tools on the remote host
        // through the helper protocol; there is no local fallback (see
        // card_run_lifecycle/ssh.rs). Every other tool stays controller-side.
        if let Some(remote) = ctx.services.remote.as_ref() {
            if remote.handles(name) {
                return remote.call(name, args);
            }
        }
        if let Builtin::BoardWrite(tool) = builtin {
            return crate::board_tools::call(tool, args, ctx, run, call_id);
        }
        if builtin == Builtin::Runbook {
            let run = run.ok_or_else(|| {
                ToolError::EgressDenied("runbook requires the permission-checked tool loop".into())
            })?;
            let project = ctx.services.project.as_deref().ok_or_else(|| {
                ToolError::EgressDenied("runbook requires a project scope".into())
            })?;
            let result = crate::hosts::agent(run.interaction.controller, args, project)
                .map_err(ToolError::Workspace)?;
            return Ok(ToolResult {
                output: result.to_string(),
                log_handle: None,
                revision: None,
            });
        }
        if matches!(builtin, Builtin::ForgeStatus | Builtin::ForgeWait) {
            let run = run.ok_or_else(|| {
                ToolError::EgressDenied(format!("{name} requires the permission-checked tool loop"))
            })?;
            return crate::forge_wait::call(name, call_id, args, ctx, run);
        }
        // LSP and structural search launch subprocesses. Even a project
        // which allows unconfined editing must run these queries read-only.
        if plan_read_only && matches!(builtin, Builtin::Diagnostics | Builtin::Ast) {
            settings.sandbox.mode = crate::sandbox::Mode::Required;
            settings.sandbox.network = crate::sandbox::Network::None;
        }
        let resources = if let Some(run) = run {
            let controller = run.interaction.controller;
            let session = run.interaction.session_id;
            let owner = run
                .worker_run_id
                .or(session)
                .unwrap_or_else(|| ctx.resource_owner());
            let mut resources = crate::resource_guard::Scope::new(
                controller.resources.clone(),
                owner,
                session,
                run.interaction.card_id,
            )
            .cancellation(run.cancellation);
            if run.worker_run_id.is_some() {
                resources = resources.worker(controller.lifecycle.clone());
            }
            if run.interaction.card_id.is_some() {
                resources = resources.card_board(controller.board.clone());
            }
            let (display, effect) = run.resource_call.unwrap_or((call_id, call_id));
            if let Some(sender) = run.resource_progress {
                resources = resources.progress(name, sender);
            }
            Some(resources.call(display, (!effect.is_empty()).then_some(effect)))
        } else {
            ctx.services.resources.as_ref().map(|store| {
                crate::resource_guard::Scope::new(
                    store.clone(),
                    ctx.resource_owner(),
                    checkpoint.and_then(|(scope, _)| scope.session),
                    checkpoint.and_then(|(scope, _)| scope.card.map(|(card, _)| card)),
                )
                .call(call_id, (!call_id.is_empty()).then_some(call_id))
            })
        };
        let resources = if builtin == Builtin::ResourceRun {
            let request = crate::resource_guard::Request::parse(args)?;
            Some(
                resources
                    .ok_or_else(|| ToolError::Workspace("Resource guard is not available.".into()))?
                    .explicit(
                        &request.resource,
                        request.exclusive,
                        request.max_hold_seconds,
                    ),
            )
        } else {
            resources
        };
        let trusted_checkout = run.and_then(|run| {
            run.worker_run_id?;
            run.interaction.card_id?;
            crate::sandbox::worker_checkout(
                run.interaction.controller,
                ctx.services.project.as_deref()?,
            )
        });
        let sandbox = Sandbox {
            verification_inputs: trusted_checkout.as_ref().and_then(|_| {
                crate::verifier::inputs(
                    &run?.interaction.controller.dir,
                    ctx.services.project.as_deref()?,
                )
            }),
            trusted_checkout,
            settings,
            read_only: plan_read_only,
            environment: run.and_then(|run| run.environment.cloned()),
            state_dir: run
                .map(|run| run.interaction.controller.dir.clone())
                .or_else(|| ctx.services.state_dir.clone()),
            resources,
            project: ctx.services.project.clone(),
            // The Managed workspace policy keys per-agent rules and grants
            // on the running agent's identity. Without it, only the
            // project-level rules apply and no grants mount.
            agent: run
                .map(|run| run.agent.to_owned())
                .or_else(|| ctx.services.agent.clone()),
            ..Default::default()
        };
        let sandbox = if checkpoint.is_some() {
            let command = match builtin {
                Builtin::Shell | Builtin::ResourceRun => Some(Builtin::arg_str(args, "command")?),
                Builtin::Tests => optional_command(args, ctx, "cargo test --quiet").ok(),
                Builtin::Diagnostics
                    if args["path"].as_str().is_none_or(|p| p.trim().is_empty()) =>
                {
                    optional_command(args, ctx, "cargo check --quiet").ok()
                }
                _ => None,
            };
            if let Some(command) = command {
                let shell = shell_program(sandbox.environment.is_some());
                sandbox
                    .prepare_command(shell, &["-c", command])
                    .map_err(|err| {
                        match run
                            .and_then(|r| r.cancellation)
                            .and_then(|token| token.reason())
                        {
                            Some(reason) if reason == err => ToolError::Interrupted(reason),
                            _ => ToolError::Workspace(err),
                        }
                    })?
            } else {
                sandbox
            }
        } else {
            sandbox
        };
        let checkpoints_own_writes = (builtin == Builtin::Edit
            && !ctx.services.platform.app_private())
            || matches!(
                builtin,
                Builtin::Ast | Builtin::GitStatus | Builtin::GitDiff
            );
        let execute = move || {
            if !ctx.services.platform.app_private()
                && sandbox.specialist_restricted()
                && matches!(
                    builtin,
                    Builtin::Read
                        | Builtin::Glob
                        | Builtin::Grep
                        | Builtin::Edit
                        | Builtin::Symbol
                        | Builtin::RepoMap
                )
            {
                sandbox
                    .assert_root(&ctx.root)
                    .map_err(ToolError::Workspace)?;
            }
            let attachment_session = ctx
                .services
                .attachment_scope
                .as_ref()
                .map(|(_, id)| id.as_str());
            let formatter = fmt
                .as_ref()
                .filter(|_| ctx.services.platform.shell_family().runs_commands())
                .map(|(settings, notices)| crate::formatters::Formatter {
                    settings,
                    sandbox: &sandbox,
                    root: &ctx.root,
                    notices,
                    session: run
                        .and_then(|run| run.interaction.session_id)
                        .or(attachment_session)
                        .unwrap_or(&ctx.card_id),
                });
            let records_own_deltas = matches!(
                builtin,
                Builtin::Shell | Builtin::ResourceRun | Builtin::Ast
            );
            let deltas_before = (records_own_deltas && formatter.is_some())
                .then(|| ctx.workspace.deltas_for(&ctx.card_id).len());
            let snapshot = formatter
                .as_ref()
                .filter(|_| {
                    !records_own_deltas
                        && builtin != Builtin::Edit
                        && builtin != Builtin::SkillManage
                        && builtin.may_write_workspace(args)
                })
                .map(|formatter| formatter.snapshot());
            let mut outcome = capture_tool(
                checkpoint.filter(|_| !checkpoints_own_writes),
                &ctx.root,
                name,
                || {
                    builtin.call(
                        args,
                        ctx,
                        run,
                        touched,
                        &sandbox,
                        formatter.as_ref(),
                        checkpoint.filter(|_| checkpoints_own_writes),
                        redirect_policy,
                        call_id,
                        self,
                        model_preview,
                    )
                },
            );
            if let Some(formatter) = formatter.as_ref() {
                let mut notices = Vec::new();
                let mut revision = None;
                if let Some(before) = deltas_before {
                    for delta in ctx
                        .workspace
                        .deltas_for(&ctx.card_id)
                        .into_iter()
                        .skip(before)
                    {
                        let path = &delta.path;
                        let (formatted, notice) = formatter.format(path, &delta.after);
                        if let Some(formatted) = formatted {
                            match capture_tool(checkpoint, &ctx.root, name, || {
                                ctx.workspace
                                    .amend_format(&delta, &formatted)
                                    .map_err(|err| ToolError::Workspace(err.to_string()))
                            }) {
                                Ok(result) => {
                                    notices.extend(notice);
                                    revision = Some(result);
                                    let _ = ctx.workspace.rebase(path, &ctx.owner);
                                }
                                Err(err) => {
                                    notices.push(format!("formatter failed: {path}: {err}"))
                                }
                            }
                        } else {
                            notices.extend(notice);
                        }
                    }
                }
                if let Some(before) = snapshot {
                    let mut files: Vec<_> = formatter
                        .snapshot()
                        .into_iter()
                        .filter(|(path, revision)| before.get(path) != Some(revision))
                        .collect();
                    files.sort_unstable();
                    for (path, expected) in files {
                        if ctx.workspace.is_protected(&path) {
                            continue;
                        }
                        // The recorded delta already passed the tool's own
                        // policy gate; the formatter only rewrites that same
                        // path, so root confinement is the whole check here.
                        let Ok(file) = workspace_path(&ctx.root, &path, None, false) else {
                            continue;
                        };
                        let Ok(source) = std::fs::read_to_string(file) else {
                            continue;
                        };
                        if crate::types::revision_of(source.as_bytes()) != expected {
                            continue;
                        }
                        let (formatted, notice) = formatter.format(&path, &source);
                        if let Some(formatted) = formatted {
                            match capture_tool(checkpoint, &ctx.root, name, || {
                                ctx.workspace
                                    .record_worker_edit(
                                        &ctx.card_id,
                                        &path,
                                        &ctx.owner,
                                        &formatted,
                                        &expected,
                                        before.get(&path),
                                    )
                                    .map_err(|err| ToolError::Workspace(err.to_string()))
                            }) {
                                Ok(delta) => {
                                    notices.extend(notice);
                                    revision = Some(delta.result_revision);
                                    let _ = ctx.workspace.rebase(&path, &ctx.owner);
                                }
                                Err(err) => {
                                    notices.push(format!("formatter failed: {path}: {err}"))
                                }
                            }
                        } else {
                            notices.extend(notice);
                        }
                    }
                }
                if !notices.is_empty() {
                    let report = notices.join("\n");
                    match &mut outcome {
                        Ok(result) => {
                            result.output.push('\n');
                            result.output.push_str(&report);
                            if revision.is_some() {
                                result.revision = revision;
                            }
                        }
                        Err(err) => *err = ToolError::Workspace(format!("{err}\n{report}")),
                    }
                }
            }
            outcome
        };
        execute()
    }
}

/// Authoritative managed-shell recovery guidance for a resource hold the guard
/// stopped. Reports the reason and the actual hold, and points at isolating
/// the hanging work and inspecting lock lifetime, instead of the generic
/// "fix before retrying" nudge that would blind-retry the command that just
/// exhausted its hold.
fn resource_hold_guidance(held_seconds: u64) -> String {
    format!(
        "\n[resource hold expired] {}: the resource guard stopped this command after about {held_seconds}s under its resource hold. That exit is the guard's stop, not a test verdict, so do not retry the command unchanged. Isolate the hanging work by running it alone under a short timeout, inspect what it waited on (lock lifetime, queue position, worker heartbeat), and only then rerun with a longer hold or a narrower command.",
        crate::resource_guard::HOLD_TIMEOUT
    )
}
