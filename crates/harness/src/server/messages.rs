use super::*;
use serde::Deserialize;

/// Channel-management action from the Conversations surface.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "lowercase")]
enum ChannelAction {
    Create,
    Join,
    Leave,
    Add,
    Remove,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelRequest {
    project: String,
    name: String,
    action: ChannelAction,
    #[serde(default)]
    agent: Option<String>,
    /// Typed room identity as listed by the hub; the display name stays in
    /// `name`. Absent on legacy requests and on create.
    #[serde(default)]
    room_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReactionRequest {
    project: String,
    id: i64,
    emoji: String,
}

impl Api {
    pub(super) fn handle_messages(
        &self,
        operation: crate::server::routes::Messages,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Messages::*;
        let routes::Call {
            path, body, token, ..
        } = *call;
        match operation {
            PostMessagesBroadcast => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                // The sender is the authenticated principal, never the payload.
                let sender = match self.principal_name(token) {
                    Ok(Some(name)) => name,
                    Ok(None) => "operator".to_string(),
                    Err(err) => return bad(&err),
                };
                let channel = payload["channel"].as_str().unwrap_or("broadcast");
                let message = payload["body"].as_str().unwrap_or("");
                let project = payload["project"].as_str().unwrap_or("");
                let recipients: Vec<&str> = payload["recipients"]
                    .as_array()
                    .map(|values| values.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                match self.controller.messaging.broadcast(
                    &sender,
                    project,
                    channel,
                    message,
                    &recipients,
                ) {
                    Ok(receipts) => ok(json!(receipts)),
                    Err(err) => bad(&err),
                }
            }
            GetMessages => self.list_messages(path, false, token),
            GetMessagesThreads => self.list_messages(path, true, token),
            GetMessagesHub => self.messages_hub(path, token),
            PostMessagesChannels => {
                let request: ChannelRequest = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.channel_action(&request, token) {
                    Ok(result) => ok(result),
                    Err(err) => bad(&err),
                }
            }
            PostMessagesReactions => {
                let request: ReactionRequest = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let reactor = match self.principal_name(token) {
                    Ok(Some(name)) => name,
                    Ok(None) => return bad("a reaction needs an authenticated reactor"),
                    Err(err) => return bad(&err),
                };
                match self.controller.messaging.react(
                    &request.project,
                    request.id,
                    &reactor,
                    &request.emoji,
                ) {
                    Ok(summary) => ok(json!({ "reactions": [summary] })),
                    Err(err) => bad(&err),
                }
            }
        }
    }

    /// The authenticated principal's display name, if a token was supplied.
    fn principal_name(&self, token: Option<&str>) -> Result<Option<String>, String> {
        match token {
            Some(token) => self
                .controller
                .auth
                .session(token)
                .map(|session| session.map(|principal| principal.name)),
            None => Ok(Some("operator".into())),
        }
    }

    fn channel_action(
        &self,
        request: &ChannelRequest,
        token: Option<&str>,
    ) -> Result<Value, String> {
        let messaging = &self.controller.messaging;
        let project = request.project.as_str();
        self.controller
            .board
            .project(project)
            .map_err(|err| err.to_string())?;
        let name = request.name.as_str();
        // Create registers a named room; a typed key has no meaning there,
        // is ignored, and would bypass the reserved-name guard below.
        if matches!(request.action, ChannelAction::Create) && request.room_key.is_some() {
            return Err("create does not take a room_key".into());
        }
        // A typed room key must describe exactly the display name it travels
        // with; inconsistent or untyped keys are refused. An untyped name
        // carrying a reserved prefix is ambiguous — it would alias the typed
        // room instead of naming this one — and is refused.
        let room_key = match request.room_key.as_deref() {
            Some(key) => {
                let (display, key) = crate::messaging::room_key_parts(key)?;
                if display != name {
                    return Err("room_key does not match the channel name".into());
                }
                if let Some(card) = key.strip_prefix("card:") {
                    self.check_feature_card(project, card)?;
                }
                Some(key)
            }
            None if name.starts_with("card:") || name.starts_with("named:") => {
                return Err("channel name must not carry a reserved prefix".into())
            }
            None => None,
        };
        // Membership changes for an agent must name an agent in this project
        // or the default orchestrator, which the transfer and dispatch paths
        // accept as a recipient.
        let orchestrator = self.controller.agents.global()?;
        if matches!(request.action, ChannelAction::Add | ChannelAction::Remove) {
            let agent = request
                .agent
                .as_deref()
                .filter(|agent| !agent.is_empty())
                .ok_or("add and remove require an agent")?;
            if self.controller.agents.resolve(agent, project)?.is_none()
                && agent != "operator"
                && agent != orchestrator.name
                && !messaging.has_worker(project, agent)?
            {
                return Err("agent is not in this project".into());
            }
            match request.action {
                ChannelAction::Add => match &room_key {
                    Some(key) => messaging.add_channel_member(project, key, agent)?,
                    None => messaging.add_channel_member(project, name, agent)?,
                },
                _ => match &room_key {
                    Some(key) => messaging.remove_channel_member(project, key, agent)?,
                    None => messaging.remove_channel_member(project, name, agent)?,
                },
            }
            return Ok(json!({
                "members": match &room_key {
                    Some(key) => messaging.channel_members_of(project, key)?,
                    None => messaging.channel_members(project, name)?,
                }
            }));
        }
        match request.action {
            ChannelAction::Create => {
                let creator = self.principal_name(token)?.ok_or("Sign in required.")?;
                messaging.create_channel(project, name)?;
                messaging.add_channel_member(project, name, &creator)?;
                Ok(json!({ "created": name }))
            }
            ChannelAction::Join => {
                let principal = self.principal_name(token)?;
                let member = match request.agent.as_deref().filter(|agent| !agent.is_empty()) {
                    // A self action binds to the authenticated principal; a
                    // named target is validated exactly as add.
                    Some(agent) if principal.as_deref() != Some(agent) => {
                        if self.controller.agents.resolve(agent, project)?.is_none()
                            && agent != "operator"
                            && agent != orchestrator.name
                            && !messaging.has_worker(project, agent)?
                        {
                            return Err("agent is not in this project".into());
                        }
                        agent.to_string()
                    }
                    _ => principal.ok_or("join requires an agent or a signed-in principal")?,
                };
                match &room_key {
                    Some(key) => messaging.add_channel_member(project, key, &member)?,
                    None => messaging.add_channel_member(project, name, &member)?,
                };
                Ok(json!({
                    "members": match &room_key {
                        Some(key) => messaging.channel_members_of(project, key)?,
                        None => messaging.channel_members(project, name)?,
                    }
                }))
            }
            ChannelAction::Leave => {
                let principal = self.principal_name(token)?;
                let member = match request.agent.as_deref().filter(|agent| !agent.is_empty()) {
                    Some(agent) if principal.as_deref() != Some(agent) => {
                        if self.controller.agents.resolve(agent, project)?.is_none()
                            && agent != "operator"
                            && agent != orchestrator.name
                            && !messaging.has_worker(project, agent)?
                        {
                            return Err("agent is not in this project".into());
                        }
                        agent.to_string()
                    }
                    _ => principal.ok_or("leave requires an agent or a signed-in principal")?,
                };
                match &room_key {
                    Some(key) => messaging.remove_channel_member(project, key, &member)?,
                    None => messaging.remove_channel_member(project, name, &member)?,
                };
                Ok(json!({
                    "members": match &room_key {
                        Some(key) => messaging.channel_members_of(project, key)?,
                        None => messaging.channel_members(project, name)?,
                    }
                }))
            }
            ChannelAction::Add | ChannelAction::Remove => unreachable!(),
        }
    }

    /// Read-only Conversations hub: channels with membership and unread counts,
    /// agents with presence derived from real session state, and the caller.
    fn messages_hub(&self, path: &str, token: Option<&str>) -> (u16, String) {
        let Some(project) = query_param_text(path, "project").filter(|s| !s.is_empty()) else {
            return bad("project is required");
        };
        let project = project.as_str();
        let me = match self.principal_name(token) {
            Ok(name) => name,
            Err(err) => return bad(&err),
        };
        let messaging = &self.controller.messaging;
        let result = (|| -> Result<Value, String> {
            self.controller
                .board
                .project(project)
                .map_err(|err| err.to_string())?;
            let channels = messaging
                .channel_listings(project)?
                .into_iter()
                .map(|listing| {
                    // Members are read by exact membership key so a room is
                    // never confused with another room sharing its name; the
                    // unread scope stays the recorded display name.
                    let members = messaging.channel_members_of(project, &listing.key)?;
                    let unread = messaging.channel_unread(project, &listing.key, me.as_deref())?;
                    Ok(crate::messaging::ChannelOverview {
                        room_key: listing.key,
                        name: listing.name,
                        members,
                        unread,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let mut agents: Vec<Value> = Vec::new();
            for agent in self.controller.agents.list_for_project(project)? {
                agents.push(self.hub_agent_entry(project, messaging, &agent.name)?);
            }
            // The default orchestrator is a valid DM target even where the
            // project has no scoped definitions; list it like any other agent.
            let orchestrator = self.controller.agents.global()?;
            if !agents
                .iter()
                .any(|entry| entry["name"] == orchestrator.name)
            {
                agents.push(self.hub_agent_entry(project, messaging, &orchestrator.name)?);
            }
            Ok(json!({ "channels": channels, "agents": agents, "me": me }))
        })();
        match result {
            Ok(hub) => (200, hub.to_string()),
            Err(err) => bad(&err),
        }
    }

    fn hub_agent_entry(
        &self,
        project: &str,
        messaging: &crate::messaging::Messaging,
        name: &str,
    ) -> Result<Value, String> {
        let presence = self.agent_presence(project, name)?;
        Ok(json!({
            "name": name,
            "presence": presence,
            "unread": messaging.agent_unread(project, name)?,
        }))
    }

    /// Presence from real session state: an agent with a running or waiting
    /// session is online, otherwise offline.
    fn agent_presence(&self, project: &str, agent: &str) -> Result<&'static str, String> {
        let sessions = self
            .controller
            .sessions
            .list(Some(project))
            .map_err(|err| err.to_string())?;
        let online = sessions.iter().any(|session| {
            session.agent == agent
                && matches!(
                    session.status,
                    crate::sessions::SessionStatus::Running
                        | crate::sessions::SessionStatus::Waiting
                )
        });
        Ok(if online { "online" } else { "offline" })
    }
}
