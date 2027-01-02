use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InferenceRoute {
    Scripted,
    Hosted,
    Local,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectPolicy {
    pub inference: InferenceRoute,
    pub local_only: bool,
    pub offline: bool,
}

impl ProjectPolicy {
    pub fn scripted() -> Self {
        Self {
            inference: InferenceRoute::Scripted,
            local_only: false,
            offline: false,
        }
    }

    pub fn hosted() -> Self {
        Self {
            inference: InferenceRoute::Hosted,
            local_only: false,
            offline: false,
        }
    }

    pub fn local() -> Self {
        Self {
            inference: InferenceRoute::Local,
            local_only: true,
            offline: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    MissingEditor,
    NoEdits,
    IncompleteHandoff,
    /// The run stopped on a denied-write loop: managed command results kept
    /// reporting writes the workspace policy denied, with no attributed edit
    /// in between. The reason names the denied paths and the recovery path.
    DeniedWriteLoop(String),
    NoHostedFallback,
    Offline(String),
    ScriptExhausted,
    Tool(String),
    ProviderQuota(String),
    InteractionPending(String),
    SpendingPaused(String),
    ForgePending(Box<crate::forge_wait::Parked>),
    NoAdapter(InferenceRoute),
    /// The run panicked mid-flight: the session is marked unknown and waits
    /// for an operator decision; it is never replayed automatically.
    Panicked(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEditor => f.write_str("Implementation blocked: the worker has no permitted editing tool. Check the agent, profile and project permissions."),
            Self::NoEdits => f.write_str("The worker made no attributed edits after a reminder and did not substantiate a no-change claim."),
            Self::IncompleteHandoff => f.write_str("The worker stopped without accounting for every acceptance check after a reminder. Verification did not run."),
            Self::DeniedWriteLoop(reason) => write!(f, "denied-write loop stopped: {reason}"),
            Self::NoHostedFallback => write!(f, "hosted fallback refused on a local-only project"),
            Self::Offline(what) => write!(f, "offline project refuses outbound {what}"),
            Self::ScriptExhausted => write!(f, "scripted model has no more responses"),
            Self::Tool(msg) => write!(f, "tool error: {msg}"),
            Self::ProviderQuota(reason) => f.write_str(reason),
            Self::InteractionPending(id) => write!(f, "waiting for interaction {id}"),
            Self::SpendingPaused(reason) => f.write_str(reason),
            Self::ForgePending(wait) => f.write_str(&wait.label()),
            Self::NoAdapter(route) => write!(f, "no adapter for {route:?}"),
            Self::Panicked(what) => {
                write!(f, "run panicked ({what}); session marked unknown")
            }
        }
    }
}
impl std::error::Error for AgentError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelMessage {
    System(String),
    User(String),
    UserImages {
        text: String,
        images: Vec<ImageInput>,
    },
    /// The model's own turn. Tool protocols require the call that a result
    /// answers to precede that result in the history.
    Assistant {
        text: String,
        tool_calls: Vec<ToolCall>,
    },
    ToolResult {
        id: String,
        output: String,
    },
    /// Provider data of the assistant message that follows.
    Reply(Box<Reply>),
    /// Changing context at its place in the history: facts, skills, the turn
    /// meter or loaded guidance. Every later request carries it again, unchanged.
    /// Compaction removes it, except when it is durable.
    Context {
        text: String,
        durable: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Commentary,
    FinalAnswer,
}

/// Why a provider reply stopped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StopKind {
    #[default]
    Final,
    /// The model has not finished its turn.
    Commentary,
    /// The output limit cut the reply.
    Truncated,
    /// The prompt reached the model context window before the reply finished.
    ContextExceeded,
    /// The provider timed out on the server before the reply finished.
    ServerTimeout,
    Refused,
    /// The reply holds nothing to act on.
    Empty,
    /// The provider gave a stop reason that the adapter does not know.
    Unknown,
}

/// What a provider said about one reply, beyond its text and calls. It stays
/// in memory: the items can hold encrypted reasoning.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub phase: Option<Phase>,
    pub stop: StopKind,
    /// The provider and model that can take `items` back.
    pub key: String,
    /// The provider's own output items, in their order.
    pub items: Vec<Value>,
}

impl fmt::Debug for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reply")
            .field("phase", &self.phase)
            .field("stop", &self.stop)
            .field("items", &self.items.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ImageInput {
    pub mime: String,
    pub data_base64: String,
}

impl fmt::Debug for ImageInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageInput")
            .field("mime", &self.mime)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Keep the request and prompt-compaction reserve in sync. Leave at least
/// seven eighths of a large window for history, tools and instructions.
pub(crate) fn reply_budget(window: Option<u64>) -> u64 {
    window.map_or(4096, |size| (size / 8).clamp(4096, 16_384))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelResponse {
    Text(String),
    /// A provider-confirmed output cutoff, never a complete tool invocation.
    Truncated(String),
    ToolCalls(Vec<ToolCall>),
    /// The current turn can be sent again on a different route target.
    ModelSwitched {
        from: String,
        to: String,
        reason: String,
    },
}

#[derive(Clone, Default)]
pub struct InferenceMeasurements {
    pub requests: u64,
    pub errors: u64,
    pub reasoning_tokens: u64,
    pub ttft_ms: Option<u64>,
    pub estimated: bool,
}

#[derive(Clone)]
pub struct ModelUsage {
    pub provider: crate::provider_config::ProviderConfig,
    pub sample: UsageSample,
    pub metrics: InferenceMeasurements,
    pub turns: usize,
}

pub trait ModelAdapter: Send {
    fn route(&self) -> InferenceRoute;
    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError>;
    #[doc(hidden)]
    fn infer_with_spending(
        &self,
        messages: &[ModelMessage],
        spend: Option<&crate::spending::RunSpend<'_>>,
    ) -> Result<ModelResponse, AgentError> {
        if let Some(spend) = spend {
            spend.admit()?;
        }
        self.infer(messages)
    }
    #[doc(hidden)]
    fn records_requests(&self) -> bool {
        false
    }
    /// Text already sent to observers and not yet recorded: an interrupted
    /// reply, or the text that came with tool calls.
    fn take_partial(&self) -> String {
        String::new()
    }
    /// Provider data of the last reply, taken once.
    fn take_reply(&self) -> Option<Reply> {
        None
    }
    /// Record that the loop compacted the prompt before the next request.
    fn note_compaction(&self) {}
    /// The last message of the next request is a note for that request only.
    fn request_note(&self, _present: bool) {}
    /// Output tokens of the next request. The prompt budget reserves them.
    fn reply_budget(&self) -> Option<u64> {
        None
    }
    /// Raise the output limit for the next request after a reply that reached
    /// it. False when the model permits no larger limit.
    fn raise_reply_budget(&self) -> bool {
        false
    }
    /// The estimated size of the next prompt: a raise must leave room for it.
    fn prompt_size(&self, _tokens: usize) {}
    /// The turn meter must stay at its place in the history too.
    fn keeps_meter(&self) -> bool {
        false
    }
    /// A change of the request form that must be recorded, taken once.
    fn take_fallback_notice(&self) -> Option<String> {
        None
    }
    /// A run waiting synchronously for tasks or approvals is not using inference.
    fn yield_provider(&self) {}
    #[doc(hidden)]
    fn inline_queue_head(&self) -> Option<String> {
        None
    }
    fn accepts_images(&self) -> bool {
        false
    }
    /// Usage observed by this adapter for its replies. Defaults to unknown.
    fn sample(&self) -> UsageSample {
        UsageSample::default()
    }
    fn usage_measurements(&self) -> Option<InferenceMeasurements> {
        None
    }
    fn usage_provider(&self) -> Option<&crate::provider_config::ProviderConfig> {
        None
    }
    fn model_usage(&self) -> Option<Vec<ModelUsage>> {
        None
    }
    fn context_budget(&self) -> Option<usize> {
        None
    }
    fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
        None
    }
    #[doc(hidden)]
    fn meter_reading(&self) -> crate::turn_meter::Reading {
        crate::turn_meter::Reading::default()
    }
}

/// Deterministic model used by tests. Each call consumes one scripted reply.
pub struct ScriptedModel {
    responses: Mutex<VecDeque<ModelResponse>>,
}

impl ScriptedModel {
    pub fn new(responses: Vec<ModelResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
        }
    }
}

impl ModelAdapter for ScriptedModel {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Scripted
    }

    fn infer(&self, _messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        self.responses
            .lock()
            .map_err(|e| AgentError::Tool(e.to_string()))?
            .pop_front()
            .ok_or(AgentError::ScriptExhausted)
    }
}

/// Hosted inference adapter. Network access is decided by the router, not by
/// the tool egress policy, so the two cannot be confused.
pub struct HostedAdapter {
    responses: Mutex<VecDeque<ModelResponse>>,
}

impl HostedAdapter {
    pub fn new(responses: Vec<ModelResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
        }
    }
}

impl ModelAdapter for HostedAdapter {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Hosted
    }

    fn infer(&self, _messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        self.responses
            .lock()
            .map_err(|e| AgentError::Tool(e.to_string()))?
            .pop_front()
            .ok_or(AgentError::ScriptExhausted)
    }
}

/// Local adapter: inference runs on the host and needs no outbound access.
pub struct LocalAdapter {
    responses: Mutex<VecDeque<ModelResponse>>,
}

impl LocalAdapter {
    pub fn new(responses: Vec<ModelResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
        }
    }
}

impl ModelAdapter for LocalAdapter {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Local
    }

    fn infer(&self, _messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        self.responses
            .lock()
            .map_err(|e| AgentError::Tool(e.to_string()))?
            .pop_front()
            .ok_or(AgentError::ScriptExhausted)
    }
}

pub struct InferenceRouter {
    adapters: HashMap<InferenceRoute, Box<dyn ModelAdapter>>,
}

impl InferenceRouter {
    pub fn new(adapters: Vec<Box<dyn ModelAdapter>>) -> Self {
        let adapters = adapters.into_iter().map(|a| (a.route(), a)).collect();
        Self { adapters }
    }

    /// Select an adapter under the project policy. There is no implicit
    /// fallback: a refused hosted route is an error, not a switch to local.
    pub fn select(&self, policy: ProjectPolicy) -> Result<&dyn ModelAdapter, AgentError> {
        let adapter = self
            .adapters
            .get(&policy.inference)
            .map(|a| a.as_ref())
            .ok_or(AgentError::NoAdapter(policy.inference))?;
        if policy.offline && policy.inference == InferenceRoute::Hosted {
            return Err(AgentError::Offline("hosted inference".to_string()));
        }
        if policy.local_only && adapter.route() == InferenceRoute::Hosted {
            return Err(AgentError::NoHostedFallback);
        }
        Ok(adapter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub tool: Option<String>,
    pub result: ToolResult,
}

pub struct AgentLoop {
    pub router: InferenceRouter,
    pub tools: ToolRegistry,
}

/// Run-start context data delivered as a `ModelMessage::Context` message
/// rather than concatenated into `ModelMessage::System`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBlock {
    pub text: String,
    pub durable: bool,
}

/// Optional observability and control surfaces for one run.
pub struct RunOptions<'a> {
    pub agent: Option<&'a AgentDefinition>,
    pub sessions: Option<&'a SessionRegistry>,
    pub session_id: Option<&'a str>,
    pub traces: Option<&'a TraceStore>,
    pub usage: Option<&'a UsageLedger>,
    pub usage_kind: UsageKind,
    pub usage_session_id: Option<&'a str>,
    pub effects: Option<&'a EffectLedger>,
    pub lifecycle: Option<&'a Lifecycle>,
    pub run_id: Option<&'a str>,
    pub card_attempt: Option<&'a str>,
    pub providers: Option<&'a ProviderStore>,
    pub provider_id: Option<&'a str>,
    pub permissions: Option<&'a PermissionStore>,
    pub routes: Option<&'a ModelRouteStore>,
    pub route_key: Option<&'a str>,
    pub plugins: Option<&'a crate::plugin_api::PluginStore>,
    /// How long an Ask-gated tool waits in-run for an operator decision
    /// before deferring. Default 45 seconds; zero disables waiting.
    pub approval_wait: Option<std::time::Duration>,
    /// Operator interaction wait. Defaults to 10 minutes in chat and 45
    /// seconds for card runs unless the caller sets a policy.
    pub interaction_wait: Option<std::time::Duration>,
    pub interactions: Option<crate::tools::InteractionContext<'a>>,
    #[doc(hidden)]
    pub editor: Option<&'a crate::editor_chat::Editor<'a>>,
    #[doc(hidden)]
    pub editor_turn: Option<i64>,
    /// Context pressure bound in estimated tokens. When the conversation
    /// passes it, the loop compacts mechanically (soft compaction keeps the
    /// summary and the recent window). None uses the adapter's limits, if known.
    pub context_budget: Option<usize>,
    /// Earlier conversation turns placed between the system prompt and the
    /// goal (interactive chat).
    pub history: Option<&'a [ModelMessage]>,
    /// Image data for the initial user turn. Never included in logs.
    pub user_images: &'a [ImageInput],
    /// The original user text when the model's goal is a private expansion.
    pub audit_goal: Option<&'a str>,
    /// Extra system text appended after the agent's own prompt (chat guidance
    /// rules and static prompt sections; never untrusted or dynamic context).
    pub system_extra: Option<&'a str>,
    /// Context blocks delivered as `ModelMessage::Context` messages after the
    /// current user goal (never concatenated into `ModelMessage::System`).
    pub context_blocks: &'a [ContextBlock],
    /// Checkout context for a card run, separate from its durable instructions.
    pub repo_map: Option<crate::repo_map::Focus>,
    /// Receives each tool call, tool result and approval wait as it happens,
    /// on the loop's own thread.
    pub observer: Option<&'a (dyn Fn(crate::chat_model::ChatEvent) + Sync)>,
    /// Return a failing tool's error to the model as its result instead of
    /// ending the run, so an interactive model can correct its arguments.
    /// Workers keep the default (false), but a recoverable error
    /// (`ToolError::recoverable`: a mis-targeted edit or bad arguments) still
    /// returns to the worker so it can retry within the turn limit.
    pub tool_errors_to_model: bool,
    /// A planning turn cannot execute anything beyond read queries.
    pub plan_read_only: bool,
    pub phase: Option<crate::model_routing::RunPhase>,
    /// Keep the session and worker active after a successful intermediate phase.
    pub continue_run: bool,
    /// Called before each model request. An error sends nothing.
    #[doc(hidden)]
    pub before_request: Option<&'a (dyn Fn() -> Result<(), String> + Sync)>,
    pub checkpoint: Option<crate::checkpoints::RunScope<'a>>,
    #[doc(hidden)]
    pub subagent: Option<SubagentRun<'a>>,
    #[doc(hidden)]
    pub task_parent: Option<&'a Mutex<Option<crate::sessions::Session>>>,
    #[doc(hidden)]
    pub task_attachments: &'a [&'a str],
    #[doc(hidden)]
    pub first_task: Option<ToolCall>,
    #[doc(hidden)]
    pub initial_user_recorded: bool,
    #[doc(hidden)]
    pub delegated_tools: Option<&'a [String]>,
    #[doc(hidden)]
    pub permission_ceilings: &'a [crate::tool_permissions::PermissionSet],
    #[doc(hidden)]
    pub card_budget: Option<(&'a crate::budget::BudgetLedger, &'a str)>,
    #[doc(hidden)]
    pub deadline: Option<crate::subagents::Deadline>,
    /// The turn count of a card run or scheduled prompt. Its subagents share it.
    #[doc(hidden)]
    pub run_meter: Option<crate::run_budget::RunMeter>,
    /// Set when the panel draws the replies of this run: a wrong openui-lang
    /// block goes back to the agent. When that request fails, the loop puts
    /// the reply to end the turn with here.
    #[doc(hidden)]
    pub correct_blocks: Option<&'a Mutex<Option<String>>>,
    #[doc(hidden)]
    pub defer_terminal_handoff: bool,
    #[doc(hidden)]
    pub environment: Option<&'a crate::environments::Runtime>,
}

impl Default for RunOptions<'_> {
    fn default() -> Self {
        Self {
            agent: None,
            sessions: None,
            session_id: None,
            traces: None,
            usage: None,
            usage_kind: UsageKind::Other,
            usage_session_id: None,
            effects: None,
            lifecycle: None,
            run_id: None,
            card_attempt: None,
            providers: None,
            provider_id: None,
            permissions: None,
            routes: None,
            route_key: None,
            plugins: None,
            approval_wait: None,
            interaction_wait: None,
            interactions: None,
            editor: None,
            editor_turn: None,
            context_budget: None,
            history: None,
            user_images: &[],
            audit_goal: None,
            system_extra: None,
            context_blocks: &[],
            repo_map: None,
            observer: None,
            tool_errors_to_model: false,
            plan_read_only: false,
            phase: None,
            continue_run: false,
            before_request: None,
            checkpoint: None,
            subagent: None,
            task_parent: None,
            task_attachments: &[],
            first_task: None,
            initial_user_recorded: false,
            delegated_tools: None,
            permission_ceilings: &[],
            card_budget: None,
            deadline: None,
            run_meter: None,
            correct_blocks: None,
            defer_terminal_handoff: false,
            environment: None,
        }
    }
}
