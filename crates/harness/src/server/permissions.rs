use super::*;

impl Api {
    pub(super) fn handle_permissions(
        &self,
        operation: crate::server::routes::Permissions,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Permissions::*;
        let routes::Call {
            parts,
            path,
            body,
            token,
            ..
        } = *call;
        match operation {
            GetPermissionsAgentSaved => {
                let agent = &parts[2];
                match self.controller.permissions.saved(agent) {
                    Ok(saved) => ok(json!({"agent": agent, "saved": saved})),
                    Err(err) => bad(&err),
                }
            }
            GetPermissionsPending => {
                let show_previews = match self.approval_principal_role(token) {
                    Ok(role) => role.is_some_and(|r| r >= crate::auth::Role::Operator),
                    Err(refusal) => return refusal,
                };
                let agent = query_param(path, "agent");
                match self.controller.permissions.pending(agent.as_deref()) {
                    Ok(mut requests) => {
                        requests.retain(|request| {
                            // Creation is still reviewed only in the live Chat turn.
                            request.tool != crate::chat_agent_create::NAME
                                && (show_previews
                                    || (request.proposal.is_none()
                                        && !crate::tool_permissions::requires_approval_preview(
                                            &request.tool,
                                        )))
                        });
                        ok(json!(requests))
                    }
                    Err(err) => bad(&err),
                }
            }
            GetPermissionsAgent => {
                let agent = &parts[2];
                match self.controller.permissions.get(agent) {
                    Ok(mut set) => {
                        set.order = Some(set.order());
                        ok(json!(set))
                    }
                    Err(err) => bad(&err),
                }
            }
            PutPermissionsAgent => {
                let agent = &parts[2];
                let mut set: crate::tool_permissions::PermissionSet =
                    match serde_json::from_str(body) {
                        Ok(set) => set,
                        Err(err) => return bad(&err.to_string()),
                    };
                set.order = Some(set.order());
                match self.controller.permissions.set(agent, &set) {
                    Ok(()) => ok(json!(set)),
                    Err(err) => bad(&err),
                }
            }
            PostPermissionsAgentRequest => {
                let agent = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self.controller.permissions.request(
                    agent,
                    payload["tool"].as_str().unwrap_or(""),
                    payload["arguments_hash"].as_str().unwrap_or(""),
                ) {
                    Ok(request) => (201, serde_json::to_string(&request).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            PostPermissionsApprovalsIdApprove => {
                let id = &parts[3];
                let role = match self.authorize_approval_decision(id, token, true) {
                    Ok(role) => role,
                    Err(refusal) => return refusal,
                };
                #[derive(serde::Deserialize, Default)]
                struct ApprovalInput {
                    #[serde(default)]
                    remember: crate::tool_permissions::Remember,
                    reviewed_hash: Option<String>,
                }
                let input: ApprovalInput = if body.trim().is_empty() {
                    ApprovalInput::default()
                } else {
                    match serde_json::from_str(body) {
                        Ok(input) => input,
                        Err(err) => return bad(&err.to_string()),
                    }
                };
                match self.controller.permissions.resolve_external(
                    id,
                    true,
                    input.remember,
                    role,
                    input.reviewed_hash.as_deref(),
                ) {
                    Ok(request) => ok(json!(request)),
                    Err(err) => bad(&err),
                }
            }
            PostPermissionsApprovalsIdDeny => {
                let id = &parts[3];
                let role = match self.authorize_approval_decision(id, token, false) {
                    Ok(role) => role,
                    Err(refusal) => return refusal,
                };
                match self.controller.permissions.resolve_external(
                    id,
                    false,
                    crate::tool_permissions::Remember::Once,
                    role,
                    None,
                ) {
                    Ok(request) => ok(json!(request)),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
