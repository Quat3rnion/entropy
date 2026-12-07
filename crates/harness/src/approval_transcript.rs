//! One safe display record for a tool approval, regardless of dispatcher.

use crate::chat_model::ChatEvent;
use crate::sessions::SessionRegistry;
use crate::tool_permissions::{ApprovalRequest, PermissionStore};
use serde_json::{json, Value};

#[derive(Default)]
pub(crate) struct ToolApproval(Option<(ChatEvent, Option<String>)>);

impl ToolApproval {
    pub(crate) fn pending(
        &mut self,
        call_id: &str,
        args: &Value,
        request: &ApprovalRequest,
        transcript: Option<(&SessionRegistry, &str)>,
    ) -> ChatEvent {
        let event = ChatEvent::AwaitingApproval {
            id: call_id.into(),
            name: request.tool.clone(),
            request_id: request.id.clone(),
            arguments: crate::agent::display_tool_arguments(&request.tool, args),
            resources: crate::tool_permissions::display_resources(request, args),
            remember_options: request.remember_options.clone(),
            transcript_session: None,
        };
        let tracked = self.0.insert((event, request.session.clone()));
        if let Some((sessions, id)) = transcript {
            Self::write_record(tracked, sessions, id);
        }
        tracked.0.clone()
    }

    pub(crate) fn record(&mut self, sessions: &SessionRegistry, id: &str) {
        if let Some(tracked) = &mut self.0 {
            Self::write_record(tracked, sessions, id);
        }
    }

    fn write_record(
        (event, approval_session): &mut (ChatEvent, Option<String>),
        sessions: &SessionRegistry,
        id: &str,
    ) {
        let ChatEvent::AwaitingApproval {
            name,
            request_id,
            arguments,
            resources,
            remember_options,
            transcript_session,
            ..
        } = event
        else {
            return;
        };
        let info = json!({
            "name":name, "request_id":request_id, "arguments":arguments,
            "resources":resources, "remember_options":remember_options,
            "approval_session":approval_session,
        });
        if sessions
            .append(id, "tool_approval", &info.to_string())
            .is_ok()
        {
            *transcript_session = Some(id.to_owned());
        }
    }

    pub(crate) fn resolved(&self, store: Option<&PermissionStore>) -> Option<ChatEvent> {
        let Some((
            ChatEvent::AwaitingApproval {
                request_id,
                transcript_session,
                ..
            },
            session,
        )) = &self.0
        else {
            return None;
        };
        let (state, remembered) = store?
            .transcript_decision(session.as_deref(), request_id)
            .ok()??;
        (state != "pending").then(|| ChatEvent::ApprovalResolved {
            request_id: request_id.clone(),
            state,
            remembered,
            transcript_session: transcript_session.clone(),
        })
    }
}
