//! Model/tool loop with deterministic scripted inference.
//!
//! Inference routing is separate from tool egress. A local-only project never
//! falls back to a hosted model, and an offline project permits neither
//! hosted inference nor network tools.

use crate::tools::{ToolContext, ToolEgress, ToolRegistry, ToolResult};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Mutex;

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
    NoHostedFallback,
    Offline(String),
    ScriptExhausted,
    Tool(String),
    NoAdapter(InferenceRoute),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHostedFallback => write!(f, "hosted fallback refused on a local-only project"),
            Self::Offline(what) => write!(f, "offline project refuses outbound {what}"),
            Self::ScriptExhausted => write!(f, "scripted model has no more responses"),
            Self::Tool(msg) => write!(f, "tool error: {msg}"),
            Self::NoAdapter(route) => write!(f, "no adapter for {route:?}"),
        }
    }
}
impl std::error::Error for AgentError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelMessage {
    System(String),
    User(String),
    ToolResult { id: String, output: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelResponse {
    Text(String),
    ToolCalls(Vec<ToolCall>),
}

pub trait ModelAdapter: Send {
    fn route(&self) -> InferenceRoute;
    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError>;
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
        let adapters = adapters
            .into_iter()
            .map(|a| (a.route(), a))
            .collect();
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

impl AgentLoop {
    pub fn new(router: InferenceRouter, tools: ToolRegistry) -> Self {
        Self { router, tools }
    }

    /// Run the loop until the model returns text. Tool calls are executed
    /// through the registry and their results are fed back to the model.
    pub fn run(
        &self,
        goal: &str,
        policy: ProjectPolicy,
        ctx: &ToolContext,
    ) -> Result<Vec<Step>, AgentError> {
        let adapter = self.router.select(policy)?;
        let egress = ToolEgress {
            policy: if policy.offline {
                crate::tools::NetworkPolicy::Offline
            } else if policy.local_only {
                crate::tools::NetworkPolicy::LocalOnly
            } else {
                crate::tools::NetworkPolicy::Online
            },
        };
        let mut messages = vec![
            ModelMessage::System("You are a harness worker. Use tools, then finish with text."
                .to_string()),
            ModelMessage::User(goal.to_string()),
        ];
        let mut steps = Vec::new();
        loop {
            let response = adapter.infer(&messages)?;
            match response {
                ModelResponse::Text(text) => {
                    messages.push(ModelMessage::User(format!("final: {text}")));
                    return Ok(steps);
                }
                ModelResponse::ToolCalls(calls) => {
                    if calls.is_empty() {
                        return Ok(steps);
                    }
                    for call in calls {
                        let result = self
                            .tools
                            .call(&call.name, &call.arguments, ctx, &egress)
                            .map_err(|e| AgentError::Tool(e.to_string()))?;
                        messages.push(ModelMessage::ToolResult {
                            id: call.id,
                            output: result.output.clone(),
                        });
                        steps.push(Step {
                            tool: Some(call.name),
                            result,
                        });
                    }
                }
            }
        }
    }
}
