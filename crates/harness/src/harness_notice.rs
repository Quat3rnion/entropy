//! Display records from the harness, not messages for the model.

use crate::chat_model::ChatEvent;
use crate::plugin_api::HookOutcome;
use crate::sessions::SessionRegistry;
use serde::Serialize;
use uuid::Uuid;

pub(crate) const ROLE: &str = "harness_notice";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessNotice {
    pub id: Uuid,
    #[serde(flatten)]
    pub kind: HarnessNoticeKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarnessNoticeKind {
    Compaction {
        before_tokens: usize,
        after_tokens: usize,
    },
    Plugin {
        event: PluginHook,
        outcome: PluginNoticeOutcome,
    },
}

/// Only controller-selected hook names can appear in a notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginHook {
    SessionStart,
    SessionEnd,
    AgentStart,
    AgentEnd,
    ModelRequest,
    ModelResponse,
    ToolCall,
    ToolResult,
    PermissionEvaluate,
}

impl PluginHook {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::SessionStart => "session_start",
            Self::SessionEnd => "session_end",
            Self::AgentStart => "agent_start",
            Self::AgentEnd => "agent_end",
            Self::ModelRequest => "model_request",
            Self::ModelResponse => "model_response",
            Self::ToolCall => "tool_call",
            Self::ToolResult => "tool_result",
            Self::PermissionEvaluate => "permission_evaluate",
        }
    }

    /// A block takes precedence over observer errors for the same dispatch.
    pub(crate) fn notice(
        self,
        outcome: &HookOutcome,
        observer_failed: bool,
    ) -> Option<HarnessNoticeKind> {
        let outcome = if outcome.blocked.is_some() {
            PluginNoticeOutcome::Blocked
        } else if observer_failed || !outcome.errors.is_empty() {
            PluginNoticeOutcome::Failed
        } else {
            return None;
        };
        Some(HarnessNoticeKind::Plugin {
            event: self,
            outcome,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginNoticeOutcome {
    Blocked,
    Failed,
}

/// For a recorded session, send only after the transcript write succeeds.
/// For an unrecorded turn, the notice is live only.
pub(crate) fn record(
    session: Option<(&SessionRegistry, &str)>,
    kind: HarnessNoticeKind,
) -> Option<ChatEvent> {
    let notice = HarnessNotice {
        id: Uuid::new_v4(),
        kind,
    };
    if let Some((sessions, id)) = session {
        let text = serde_json::to_string(&notice).ok()?;
        sessions.append(id, ROLE, &text).ok()?;
    }
    Some(ChatEvent::HarnessNotice(notice))
}
