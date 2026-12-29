//! Controller HTTP API. The web board and the CLI use the same operations;
//! the handler is a plain function so parity can be tested without a socket.

use crate::chat_attachments::ChatAttachment;
use crate::controller::{ChatSelection, Controller};
use crate::verifier::CheckOutcome;
use serde_json::{json, Value};
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;
use tiny_http::{Header, Method, Response, StatusCode};

mod acp;
mod agents;
mod board_meta;
mod boards;
mod cards;
mod chat;
mod checkpoints;
mod commands;
mod compaction;
mod concurrency;
mod connected_forge;
mod event_memory;
mod extensions;
mod forge;
mod fs;
mod git;
mod guard;
mod hosts;
mod interactions;
mod knowledge;
mod load;
mod lsp;
mod mcp;
mod memory;
mod messages;
mod messaging_gateway;
mod model_routes;
mod notifications;
mod openapi;
mod panel;
mod permissions;
mod plans;
mod plugins;
mod pricing;
mod profiles;
mod projects;
mod providers;
mod push;
mod queue;
mod recipes;
mod registry;
mod routes;
mod runs;
mod schedules;
mod sessions;
mod settings;
mod skills_hub;
mod ssh_checkout;
mod ssh_git_credentials;
mod ssh_projects;
mod ssh_workspace;
mod system;
pub(crate) mod terminals;
pub(crate) mod tool_catalogue;
mod tools;
mod trajectories;
mod transfers;

#[cfg(test)]
mod connected_forge_tests;

use routes::Inner;
use routes::Socket;

fn chat_selection(payload: &Value) -> Result<ChatSelection<'_>, &'static str> {
    let model = match payload.get("model") {
        Some(value) => Some(value.as_str().ok_or("model must be a string")?),
        None => None,
    };
    Ok(ChatSelection {
        provider_id: payload["provider_id"].as_str(),
        model,
        route_key: payload["route_key"].as_str(),
        ..Default::default()
    })
}

#[doc(hidden)]
pub use openapi::{document as openapi_document, excluded_operations as openapi_exclusions};

/// What the HTTP layer saw about one request's transport. The loopback
/// proof counts only when the peer is a direct loopback address and the
/// request carries the exact positive Host and Origin of this listener;
/// stripped or forwarded headers disqualify it.
#[derive(Clone, Copy)]
pub struct Transport {
    pub loopback: bool,
    pub direct_authority: bool,
}

impl Transport {
    pub(crate) fn direct_loopback(self) -> bool {
        self.loopback && self.direct_authority
    }
}

/// The reads that can hold the output of a root script.
fn holds_root_output(route: &str) -> bool {
    route.starts_with("/api/interactions") || route.ends_with("/transcript")
}

#[cfg(test)]
mod timer_tests;

/// The boundary of one timer thread. A panic in a pass is caught, so the next
/// pass runs at the normal interval.
struct TimerThread {
    name: &'static str,
    /// The operator has the notification for this controller run.
    reported: bool,
}

impl TimerThread {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            reported: false,
        }
    }

    fn pass(&mut self, controller: &Controller, pass: impl FnOnce()) {
        let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(pass)) else {
            return;
        };
        let message = payload
            .downcast_ref::<&'static str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("panic without a message");
        let text = format!(
            "The {} sweep panicked: {}",
            self.name,
            crate::traces::TraceStore::redact(message)
        );
        eprintln!("{text}");
        // These locks protect no data: they only keep two passes apart. A
        // poisoned one would fail every later pass.
        controller.queue_drain.clear_poison();
        controller.publish_gate.clear_poison();
        controller.feed_sweep.clear_poison();
        controller.spend_gate.clear_poison();
        if !self.reported {
            self.reported = controller
                .notifications
                .append(
                    crate::notifications::NotificationKind::Warning,
                    "Background sweep failed",
                    &format!("{text}. The sweep runs again at its next interval."),
                    None,
                    None,
                )
                .is_ok();
        }
    }
}

pub struct Api {
    pub controller: Arc<Controller>,
    push_relay: Option<push::Relay>,
    require_auth: bool,
    panel: Option<panel::Panel>,
    local_origin: Option<std::net::SocketAddr>,
    phone_token: Option<String>,
    /// Proxies on other addresses whose HTTPS statement is trusted.
    trusted_proxies: Vec<std::net::IpAddr>,
    /// Launch-scoped loopback proof for interactive routes while sign-in is
    /// off. The panel carries it in a SameSite=Strict cookie; the value is
    /// never derivable from a request an attacker can forge.
    interactive_token: String,
    /// The address the controller listens on, recorded once serving starts.
    /// Proof issuance only accepts a Host/Origin that names this exact
    /// loopback address, port included.
    listen_address: std::sync::OnceLock<std::net::SocketAddr>,
    /// `ENTROPY_ALLOW_OPEN_LISTEN`, and the host name of the listen address.
    open_listen: bool,
    listen_name: std::sync::OnceLock<String>,
    terminals: terminals::Sessions,
    editor_requests: crate::editor_chat::Requests,
    provider_sign_ins: Arc<crate::provider_oauth::Attempts>,
    /// Repository-scoped Git credential grant store, opened once on first
    /// use with the controller's encrypted secret store (see
    /// server/ssh_git_credentials.rs).
    ssh_git_credentials: std::sync::OnceLock<
        Result<crate::ssh_projects::git_credentials::GitCredentialStore, String>,
    >,
    polled_reads: load::Gate,
    password_checks: load::Gate,
    sign_in_delay: load::Throttle,
    sign_in_delay_unit: std::time::Duration,
    repo_reads: load::SharedReads<Result<Value, String>>,
    #[cfg(test)]
    connected_forge_fixture:
        Option<Result<crate::forge_instances::ForgeInstances, crate::forge_instances::ConfigError>>,
}

impl Api {
    pub fn new(controller: Arc<Controller>) -> Self {
        controller
            .dispatch_owner
            .get_or_init(|| Arc::downgrade(&controller));
        controller
            .naming_owner
            .get_or_init(|| Arc::downgrade(&controller));
        let require_auth = Self::require_auth_setting();
        if require_auth {
            controller.root.require_sign_in();
        }
        crate::root_access::watch(&controller);
        Self {
            push_relay: std::env::var("ENTROPY_PUSH_RELAY_ORIGIN")
                .ok()
                .and_then(|s| push::Relay::new(&s)),
            controller,
            require_auth,
            panel: None,
            local_origin: None,
            phone_token: None,
            trusted_proxies: std::env::var("ENTROPY_TRUSTED_PROXY")
                .unwrap_or_default()
                .split(',')
                .filter_map(|address| address.trim().parse::<std::net::IpAddr>().ok())
                .map(|address| address.to_canonical())
                .collect(),
            interactive_token: format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4()),
            listen_address: std::sync::OnceLock::new(),
            open_listen: Self::allow_open_listen(),
            listen_name: std::sync::OnceLock::new(),
            terminals: Default::default(),
            editor_requests: Default::default(),
            provider_sign_ins: Default::default(),
            ssh_git_credentials: std::sync::OnceLock::new(),
            polled_reads: load::Gate::new(load::POLLED_READS),
            password_checks: load::Gate::new(load::PASSWORD_CHECKS),
            sign_in_delay: Default::default(),
            sign_in_delay_unit: std::time::Duration::from_secs(1),
            repo_reads: Default::default(),
            #[cfg(test)]
            connected_forge_fixture: None,
        }
    }

    /// `ENTROPY_REQUIRE_AUTH` forces sign-in on.
    fn require_auth_setting() -> bool {
        std::env::var("ENTROPY_REQUIRE_AUTH")
            .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
    }

    /// Enable the panel on the same listener as the API.
    pub fn with_panel(mut self, root: &Path) -> std::io::Result<Self> {
        self.panel = Some(panel::Panel::open(root)?);
        Ok(self)
    }

    /// A bundled controller accepts only its own loopback origin. In
    /// particular, a browser cannot reach setup through a rebinding hostname.
    pub fn with_local_origin(mut self, address: std::net::SocketAddr) -> Self {
        self.require_auth = true;
        self.controller.root.require_sign_in();
        self.local_origin = Some(address);
        self
    }

    /// Loopback is not app-private on Android. The app gives its WebView
    /// a launch-scoped cookie before the first panel request. Control calls
    /// require the native header, not a cookie a page can send implicitly.
    pub fn with_phone_token(mut self, token: String) -> Self {
        self.phone_token = Some(token);
        self
    }

    /// Local mock transport for integration tests. The HTTP API cannot select
    /// a token destination, and this constructor accepts only loopback HTTP.
    #[doc(hidden)]
    pub fn with_provider_oauth_mock(self, origin: &str) -> Self {
        crate::provider_oauth::use_mock(&self.controller.providers, origin);
        self
    }

    #[doc(hidden)]
    pub fn with_sign_in_delay_unit(mut self, unit: std::time::Duration) -> Self {
        self.sign_in_delay_unit = unit;
        self
    }

    fn dispatch_json(&self, operation: Inner, call: &routes::Call<'_>) -> (u16, String) {
        use Inner::*;
        let routes::Call {
            method,
            parts,
            path,
            body,
            ..
        } = *call;
        match operation {
            // The card inspector reads this on every card. A 401 ends the panel's
            // sign-in state, so with sign-in off a request without a session gets
            // a disabled status. With sign-in on, the route gate answers 401.
            ProjectExperiment if method == "GET" && call.token.is_none() => ok(json!({
                "enabled":false,"role":null,"can_enable":false,"can_edit":false,"can_approve":false
            })),
            ProjectExperiment => {
                let request = if method == "GET" {
                    json!({"op":"status"})
                } else {
                    let Ok(request) = serde_json::from_str(body) else {
                        return bad("Expected an experiment request.");
                    };
                    request
                };
                match self
                    .controller
                    .experiment(call.token.unwrap_or_default(), parts[2], request)
                {
                    Ok(value) => ok(value),
                    Err(error) if error.starts_with("Forbidden:") => {
                        (403, json!({"error": error}).to_string())
                    }
                    Err(error) => bad(&error),
                }
            }
            GetResources | PutResourceSettings | PutResourceCapacity | DeleteResource
            | CancelResourceTicket => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Capacity {
                    capacity: usize,
                }

                let store = &self.controller.resources;
                let result = match operation {
                    GetResources => store.snapshot(),
                    PutResourceSettings => serde_json::from_str(body)
                        .map_err(|err| err.to_string())
                        .and_then(|settings| store.configure(settings)),
                    PutResourceCapacity => serde_json::from_str::<Capacity>(body)
                        .map_err(|err| err.to_string())
                        .and_then(|capacity| store.capacity(parts[2], capacity.capacity)),
                    DeleteResource => store.remove(parts[2]),
                    CancelResourceTicket => store.cancel(parts[3]),
                    _ => unreachable!(),
                };
                result.map_or_else(|err| bad(&err), |status| ok(json!(status)))
            }
            GetUpdates | PostUpdatesCheck => {
                let manual = matches!(operation, PostUpdatesCheck);
                ok(json!(self.controller.releases.check(manual)))
            }
            #[cfg(target_os = "linux")]
            GetWorkstations => {
                let Some(project) = query_param_text(path, "project") else {
                    return bad("project is required");
                };
                match self.workstation_sandbox(&project).and_then(|sandbox| {
                    crate::workstation::Workstation::list(
                        &self.controller.dir,
                        &project,
                        &sandbox,
                        &self.controller.sessions,
                    )
                }) {
                    Ok(rows) => ok(json!({"workstations": rows})),
                    Err(err) => bad(&err),
                }
            }
            #[cfg(not(target_os = "linux"))]
            GetWorkstations => not_found("not found"),
            #[cfg(target_os = "linux")]
            PostWorkstationsProjectAgentReset => {
                let project = &parts[2];
                let agent = &parts[3];
                let action = &parts[4];
                let project = percent_decode(project);
                let agent = percent_decode(agent);
                let (sandbox, workstation) =
                    match self.workstation_sandbox(&project).and_then(|sandbox| {
                        let workstation = crate::workstation::Workstation::open(
                            &self.controller.dir,
                            &project,
                            &agent,
                            &sandbox.settings.workstation,
                            false,
                        )?;
                        Ok((sandbox, workstation))
                    }) {
                        Ok(value) => value,
                        Err(err) => return bad(&err),
                    };
                let outcome = match *action {
                    "reset" => {
                        let payload = parse_json(body);
                        let Some(part) = payload["part"].as_str() else {
                            return bad("part is required");
                        };
                        workstation
                            .reset(part)
                            .and_then(|()| {
                                workstation.summary(&self.controller.dir, &sandbox, None)
                            })
                            .map(|summary| json!(summary))
                    }
                    "prune" => workstation
                        .prune()
                        .and_then(|()| workstation.summary(&self.controller.dir, &sandbox, None))
                        .map(|summary| json!(summary)),
                    _ => workstation
                        .snapshot(&self.controller.dir)
                        .map(|id| json!({"id": id})),
                };
                match outcome {
                    Ok(value) => ok(value),
                    Err(err) => bad(&err),
                }
            }
            #[cfg(not(target_os = "linux"))]
            PostWorkstationsProjectAgentReset => not_found("not found"),
            #[cfg(target_os = "linux")]
            WorkstationSnapshots => {
                use crate::workstation::{
                    RestoreRequest, Workstation, RESTORE_ALREADY_RECORDED, RESTORE_BUSY,
                    RESTORE_UNKNOWN, SNAPSHOT_NOT_FOUND,
                };

                let project = percent_decode(parts[2]);
                let agent = percent_decode(parts[3]);
                let state = &self.controller.dir;
                let workstation = match self.workstation_sandbox(&project).and_then(|sandbox| {
                    Workstation::open(
                        state,
                        &project,
                        &agent,
                        &sandbox.settings.workstation,
                        false,
                    )
                }) {
                    Ok(workstation) => workstation,
                    Err(err) if err == "workstation not found" => return not_found(&err),
                    Err(err) => return bad(&err),
                };
                if method == "GET" {
                    return match workstation.snapshots(state) {
                        Ok(rows) => ok(json!({"snapshots": rows})),
                        Err(err) => bad(&err),
                    };
                }
                let Ok(request) = serde_json::from_str::<RestoreRequest>(body) else {
                    return bad("Supply a snapshot ID and a request UUID.");
                };
                match workstation.restore(state, &self.controller.effects, &request) {
                    Ok(()) => ok(json!({"id": request.id})),
                    Err(err) => match err.as_str() {
                        SNAPSHOT_NOT_FOUND => not_found(&err),
                        RESTORE_BUSY | RESTORE_UNKNOWN | RESTORE_ALREADY_RECORDED => {
                            (409, json!({"error": err}).to_string())
                        }
                        _ => bad(&err),
                    },
                }
            }
            #[cfg(not(target_os = "linux"))]
            WorkstationSnapshots => not_found("not found"),
            GetGoalsId => {
                let id = &parts[2];
                match crate::goals::detail(&self.controller, id) {
                    Ok(Some(goal)) => ok(goal),
                    Ok(None) => not_found("Goal not found."),
                    Err(err) => bad(&err),
                }
            }
            PutGoalsId => {
                let id = &parts[2];
                let input = match serde_json::from_str(body) {
                    Ok(input) => input,
                    Err(err) => return bad(&err.to_string()),
                };
                match crate::goals::edit(&self.controller, id, input) {
                    Ok(goal) => ok(goal),
                    Err(err) => bad(&err),
                }
            }
            PostAuthPassword => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let role = match payload["role"].as_str().unwrap_or("viewer") {
                    "operator" => crate::auth::Role::Operator,
                    "admin" => crate::auth::Role::Admin,
                    "owner" => crate::auth::Role::Owner,
                    _ => crate::auth::Role::Viewer,
                };
                // The precondition names the form: "absent" creates a new user, "role-unchanged"
                // updates an existing one whose cached role must still hold. Without it the
                // legacy upsert stands.
                let precondition = match payload.get("precondition") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) if s == "absent" => {
                        Some(crate::auth::PasswordPrecondition::Absent)
                    }
                    Some(Value::String(s)) if s == "role-unchanged" => {
                        Some(crate::auth::PasswordPrecondition::RoleUnchanged)
                    }
                    Some(_) => {
                        return bad("Supply only these preconditions: absent or role-unchanged.");
                    }
                };
                let Some(_check) = self.password_checks.enter() else {
                    return password_checks_busy();
                };
                // An owner can appear after the route check. Without an owner
                // session, only a controller without an owner accepts the write.
                let owner = call
                    .token
                    .and_then(|token| self.controller.auth.session(token).ok().flatten())
                    .is_some_and(|principal| principal.role == crate::auth::Role::Owner);
                match self.controller.auth.set_password_as(
                    owner,
                    payload["name"].as_str().unwrap_or(""),
                    role,
                    payload["password"].as_str().unwrap_or(""),
                    precondition,
                ) {
                    Ok(principal) => ok(json!(principal)),
                    Err(err) if err == crate::auth::OWNER_EXISTS => {
                        (401, json!({"error": "sign in required"}).to_string())
                    }
                    Err(err)
                        if err == crate::auth::LAST_OWNER_DEMOTION
                            || err == crate::auth::USER_EXISTS
                            || err == crate::auth::USER_GONE
                            || err == crate::auth::ROLE_CHANGED =>
                    {
                        (409, json!({"error": err}).to_string())
                    }
                    Err(err) => bad(&err),
                }
            }
            PostAuthLogin => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let Some(_check) = self.password_checks.enter() else {
                    return password_checks_busy();
                };
                match self.controller.auth.authenticate(
                    payload["name"].as_str().unwrap_or(""),
                    payload["password"].as_str().unwrap_or(""),
                ) {
                    Ok(Some(session)) => ok(json!(session)),
                    Ok(None) => (401, json!({"error": "invalid credentials"}).to_string()),
                    Err(err) => bad(&err),
                }
            }
            GetAuthSession => {
                let token = query_param(path, "token").unwrap_or_default();
                match self.controller.auth.session(&token) {
                    Ok(Some(principal)) => {
                        let mut view = json!(principal);
                        view["route_hints"] = json!(routes::role_hints(principal.role));
                        ok(view)
                    }
                    Ok(None) => (401, json!({"error": "no such session"}).to_string()),
                    Err(err) => bad(&err),
                }
            }
            PostAuthRevoke => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self
                    .controller
                    .auth
                    .revoke(payload["token"].as_str().unwrap_or(""))
                {
                    Ok(()) => ok(json!({"revoked": true})),
                    Err(err) => bad(&err),
                }
            }
            PatchAgentsDefinitions | PatchProjectsProjectAgents => {
                use crate::agents::{AgentDefinition, AgentScope};
                // The definition ignores unknown fields, so read the
                // precondition from the raw body.
                let mut payload: Value = match serde_json::from_str(body) {
                    Ok(payload) => payload,
                    Err(err) => return bad(&err.to_string()),
                };
                let before = match payload
                    .as_object_mut()
                    .and_then(|fields| fields.remove("before_revision"))
                {
                    None | Some(Value::Null) => None,
                    Some(Value::String(revision)) => Some(revision),
                    Some(_) => return bad("before_revision must be a string"),
                };
                let definition: AgentDefinition = match serde_json::from_value(payload) {
                    Ok(definition) => definition,
                    Err(err) => return bad(&err.to_string()),
                };
                let scope = match operation {
                    PatchProjectsProjectAgents => AgentScope::Project(percent_decode(parts[2])),
                    _ => AgentScope::Global,
                };
                if definition.scope != scope {
                    return bad("The agent definition does not match the route scope.");
                }
                // A stored model value stays valid until an edit changes it.
                match self.controller.agents.exact_named(&definition.name, &scope) {
                    Ok(Some(stored)) if stored.definition.model != definition.model => {
                        if let Err(err) =
                            self.controller.validate_definition_edit(&definition, true)
                        {
                            return bad(&err);
                        }
                    }
                    Ok(_) => {}
                    Err(err) => return bad(&err),
                }
                match self
                    .controller
                    .replace_named_agent(&definition, before.as_deref())
                {
                    Ok(crate::agents::Replaced::Saved) => ok(json!(definition)),
                    Ok(crate::agents::Replaced::Changed) => conflict(
                        "The agent changed after it was read. Read it again before you save.",
                    ),
                    Ok(crate::agents::Replaced::Missing) => {
                        not_found("No named agent is stored in this exact scope.")
                    }
                    Err(err) => bad(&err),
                }
            }
            PostAgentsDefinitionsGlobalCreate | PostProjectsProjectAgentsCreate => {
                use crate::agents::{AgentDefinition, AgentScope};
                let mut definition: AgentDefinition = match serde_json::from_str(body) {
                    Ok(definition) => definition,
                    Err(err) => return bad(&err.to_string()),
                };
                definition.scope = match operation {
                    PostProjectsProjectAgentsCreate => {
                        AgentScope::Project(percent_decode(parts[2]))
                    }
                    _ => AgentScope::Global,
                };
                if let Err(err) = self.controller.validate_definition_edit(&definition, true) {
                    return bad(&err);
                }
                match self.controller.create_named_agent(&definition) {
                    Ok(agent) => (201, json!(agent).to_string()),
                    Err(err) => bad(&err),
                }
            }
            SessionsSessionDraft => {
                let session = parts[2];
                let Some(project) = query_param_text(path, "project").filter(|p| !p.is_empty())
                else {
                    return bad("project is required");
                };
                match self.controller.board.project(&project) {
                    Ok(_) => {}
                    Err(crate::board::BoardError::NotFound(_)) => return not_found("chat session"),
                    Err(_) => {
                        return (500, json!({"error":"chat draft unavailable"}).to_string());
                    }
                }
                // A guarded write carries `expected`: the draft text the client
                // last saw, or null when it last saw no draft. An omitted
                // `expected` stays unconditional for legacy clients. A guard
                // that does not hold is refused with 409 and changes nothing.
                let sessions = &self.controller.sessions;
                let result = match method {
                    "GET" => sessions
                        .chat_draft(session, &project)
                        .map(|text| (200, text)),
                    "PUT" => {
                        let Ok(value) = serde_json::from_str::<Value>(body) else {
                            return bad("draft text must be a string");
                        };
                        let Some(text) = value.get("text").and_then(Value::as_str) else {
                            return bad("draft text must be a string");
                        };
                        let expected = match value.get("expected") {
                            None => None,
                            Some(Value::Null) => Some(None),
                            Some(Value::String(seen)) => Some(Some(seen.as_str())),
                            Some(_) => return bad("expected draft text must be a string"),
                        };
                        sessions
                            .set_chat_draft(session, &project, Some(text), expected)
                            .map(|written| {
                                (
                                    if written { 200 } else { 409 },
                                    written.then(|| text.to_owned()),
                                )
                            })
                    }
                    _ => {
                        if body.trim().is_empty() {
                            sessions
                                .set_chat_draft(session, &project, None, None)
                                .map(|cleared| (if cleared { 200 } else { 409 }, None))
                        } else {
                            let Ok(value) = serde_json::from_str::<Value>(body) else {
                                return bad("expected draft text must be a string");
                            };
                            let Some(seen) = value.get("text").and_then(Value::as_str) else {
                                return bad("expected draft text must be a string");
                            };
                            sessions
                                .set_chat_draft(session, &project, None, Some(Some(seen)))
                                .map(|cleared| (if cleared { 200 } else { 409 }, None))
                        }
                    }
                };
                match result {
                    Ok((status, text)) => (status, json!({"text": text}).to_string()),
                    Err(crate::sessions::SessionError::NotFound(_)) => not_found("chat session"),
                    Err(_) => (500, json!({"error":"chat draft unavailable"}).to_string()),
                }
            }
        }
    }

    /// Handle a call with an optional session token from the HTTP layer.
    pub fn handle_with_auth(
        &self,
        method: &str,
        path: &str,
        body: &str,
        token: Option<&str>,
    ) -> (u16, String) {
        self.handle_with_proof(method, path, body, token, None, None)
    }

    /// The launch-scoped loopback proof. Only the panel and local tooling
    /// that read it from this process or its cookie can present it.
    #[doc(hidden)]
    pub fn interactive_proof(&self) -> &str {
        &self.interactive_token
    }

    /// Handle a call with an optional session token and, separately, the
    /// launch-scoped loopback proof a caller may present. Interactive routes
    /// accept a signed-in admin or that proof while sign-in is off, and
    /// refuse everything else. `transport` describes the HTTP layer's view
    /// of the peer and headers; a proof only counts with a direct loopback
    /// transport, so a cookie replayed through a stripping proxy fails.
    pub fn handle_with_proof(
        &self,
        method: &str,
        path: &str,
        body: &str,
        token: Option<&str>,
        proof: Option<&str>,
        transport: Option<Transport>,
    ) -> (u16, String) {
        let issued = Default::default();
        self.dispatch_call(
            method, path, body, token, proof, transport, None, &issued, true,
        )
    }

    /// A call of a browser that keeps the step-up cookie of a root approval.
    /// The third value is a new token for that cookie.
    #[doc(hidden)]
    pub fn handle_with_stepup(
        &self,
        method: &str,
        path: &str,
        body: &str,
        token: Option<&str>,
        stepup: Option<&str>,
    ) -> (u16, String, Option<String>) {
        let issued = std::cell::RefCell::new(None);
        let (status, text) =
            self.dispatch_call(method, path, body, token, None, None, stepup, &issued, true);
        (status, text, issued.into_inner())
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_call(
        &self,
        method: &str,
        path: &str,
        body: &str,
        token: Option<&str>,
        proof: Option<&str>,
        transport: Option<Transport>,
        stepup: Option<&str>,
        issued: &std::cell::RefCell<Option<String>>,
        private: bool,
    ) -> (u16, String) {
        let route = path.split('?').next().unwrap_or(path);
        let parts: Vec<_> = route.trim_matches('/').split('/').collect();
        if self.controller.on_phone() && phone_endpoint_forbidden(method, &parts) {
            return bad(crate::platform::PHONE_REFUSAL);
        }
        let entry = routes::find(method, route, &parts);
        if let Err(refusal) = self.authorize_route(entry, route, token) {
            return refusal;
        }
        if entry.is_some_and(|entry| entry.interactive) {
            // Fail closed: the role check above only binds while sign-in is
            // on. Without it, only the proof stands between a forged request
            // and a host shell, and the proof only counts over a direct
            // loopback transport.
            if !self.passes_interactive_guard(token, proof, transport) {
                return (
                    403,
                    json!({"error":"interactive access requires a signed-in admin or the loopback proof"}).to_string(),
                );
            }
        }
        if entry
            .and_then(|route| route.max_body_bytes)
            .is_some_and(|max| body.len() > max)
        {
            return body_too_large();
        }
        let call = routes::Call {
            method,
            parts: &parts,
            path,
            body,
            token,
            proof,
            transport,
            stepup,
            issued,
            private,
        };
        let (status, text) = match entry {
            Some(entry) => entry.dispatch(self, &call),
            None => not_found("not found"),
        };
        if status == 200 && method == "GET" && holds_root_output(route) {
            return (status, self.for_role(token, text));
        }
        (status, text)
    }

    /// Whether this caller sees the output of root scripts.
    fn sees_root_output(&self, token: Option<&str>) -> bool {
        !self.auth_required()
            || token
                .and_then(|token| self.controller.auth.session(token).ok().flatten())
                .is_some_and(|principal| principal.role >= crate::auth::Role::Operator)
    }

    fn for_role(&self, token: Option<&str>, text: String) -> String {
        // The cheap test first: most answers hold no root request.
        if !(text.contains("\"root\"") || text.contains("Root request for "))
            || self.sees_root_output(token)
        {
            return text;
        }
        let mut value = parse_json(&text);
        crate::root_access::hide_output(&mut value);
        value.to_string()
    }

    /// One half of the interactive guard. With sign-in on, only a signed-in
    /// admin passes. With sign-in off, only the launch proof over a direct
    /// loopback transport passes; a session does not replace it.
    fn passes_interactive_guard(
        &self,
        token: Option<&str>,
        proof: Option<&str>,
        transport: Option<Transport>,
    ) -> bool {
        if self.auth_required() {
            return token
                .and_then(|token| self.controller.auth.session(token).ok().flatten())
                .is_some_and(|principal| principal.role >= crate::auth::Role::Admin);
        }
        transport.is_some_and(Transport::direct_loopback)
            && proof.is_some_and(|proof| {
                proof.len() == self.interactive_token.len()
                    && proof
                        .bytes()
                        .zip(self.interactive_token.bytes())
                        .fold(0, |result, (a, b)| result | (a ^ b))
                        == 0
            })
    }

    /// What the HTTP layer observed about one request. Proof issuance and
    /// proof use both consume this: only a direct loopback peer that names
    /// this listener's exact Host and Origin qualifies. A missing Origin or
    /// Host, a forwarded header, or a wildcard bind reached from elsewhere
    /// all disqualify the request.
    fn request_transport(&self, request: &tiny_http::Request) -> Transport {
        let loopback = request
            .remote_addr()
            .is_some_and(|peer| peer.ip().is_loopback());
        let forwarded = guard::forwarded(request);
        let direct_authority = !forwarded
            && self.listen_address.get().is_some_and(|address| {
                let port = address.port();
                // The loopback spellings of this listener's port. A wildcard
                // bind still only serves direct loopback callers.
                let hosts: Vec<String> =
                    if address.ip().is_loopback() || address.ip().is_unspecified() {
                        vec![
                            "127.0.0.1".to_string(),
                            "localhost".to_string(),
                            "[::1]".to_string(),
                        ]
                    } else {
                        let host = match address.ip() {
                            std::net::IpAddr::V6(ipv6) => format!("[{ipv6}]"),
                            ipv4 => ipv4.to_string(),
                        };
                        vec![host, "localhost".to_string(), "[::1]".to_string()]
                    };
                let mut host_ok = false;
                let mut origin_ok = false;
                for header in request.headers() {
                    if header.field.equiv("Host") {
                        host_ok = hosts
                            .iter()
                            .any(|host| header.value.as_str() == format!("{host}:{port}"));
                    } else if header.field.equiv("Origin") {
                        origin_ok = hosts
                            .iter()
                            .any(|host| header.value.as_str() == format!("http://{host}:{port}"));
                    }
                }
                host_ok && origin_ok
            });
        Transport {
            loopback,
            direct_authority,
        }
    }

    fn approval_principal_role(
        &self,
        token: Option<&str>,
    ) -> Result<Option<crate::auth::Role>, (u16, String)> {
        Ok(token
            .map(|token| self.controller.auth.session(token))
            .transpose()
            .map_err(|err| (500, json!({"error":err}).to_string()))?
            .flatten()
            .map(|principal| principal.role))
    }

    fn authorize_approval_decision(
        &self,
        id: &str,
        token: Option<&str>,
        approve: bool,
    ) -> Result<Option<crate::auth::Role>, (u16, String)> {
        // Restricted approvals require sign-in even if the panel does not.
        let Some(required) = self
            .controller
            .permissions
            .approval_role(id, approve)
            .map_err(|err| (500, json!({"error":err}).to_string()))?
        else {
            return Ok(None);
        };
        let role_name = if required == crate::auth::Role::Admin {
            "Admin"
        } else {
            "Operator"
        };
        match self.approval_principal_role(token)? {
            None => Err((
                401,
                json!({"error":format!("Sign in as {role_name} or higher to decide this agent change.")}).to_string(),
            )),
            Some(role) if role < required => Err((
                403,
                json!({"error":format!("The {role_name} role or higher is required to decide this agent change.")})
                    .to_string(),
            )),
            Some(role) => Ok(Some(role)),
        }
    }

    fn handle_authenticated(
        &self,
        operation: routes::Authenticated,
        call: &routes::Call<'_>,
    ) -> (u16, String) {
        use routes::Authenticated::*;
        let routes::Call {
            parts,
            path,
            body,
            token,
            ..
        } = *call;
        let oauth = &self.provider_sign_ins;
        let providers = &self.controller.providers;
        let pricing = &self.controller.pricing;
        let caller = || self.provider_oauth_caller(token);
        use crate::provider_oauth;
        match operation {
            PostProvidersOauthStart => {
                let caller = match caller() {
                    Ok(c) => c,
                    Err(refusal) => return refusal,
                };
                let Ok(input) = serde_json::from_str(body) else {
                    return bad("Invalid provider sign-in request.");
                };
                oauth_result(oauth.start(providers.clone(), pricing.clone(), caller, input))
            }
            GetProvidersOauthCallback => {
                // A cross-site redirect cannot carry the Strict panel cookie.
                // The one-time state identifies an attempt initiated by a
                // still-authorized operator, and its verifier never leaves us.
                let query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
                let result = oauth.callback(providers, pricing, query);
                match result {
                    Ok(value) if value["status"] == "complete" => {
                        ok(json!({"message":"Provider connected. You can close this tab."}))
                    }
                    Ok(_) => bad("Provider sign-in did not complete. Return to the panel."),
                    Err(_) => bad("This sign-in callback is not valid or has expired."),
                }
            }
            GetProvidersOauthAttemptsId => {
                let id = &parts[4];
                let caller = match caller() {
                    Ok(c) => c,
                    Err(refusal) => return refusal,
                };
                oauth_result(oauth.status(id, &caller.principal))
            }
            PostProvidersOauthAttemptsIdCancel => {
                let id = &parts[4];
                let caller = match caller() {
                    Ok(c) => c,
                    Err(refusal) => return refusal,
                };
                oauth_result(oauth.cancel(id, &caller.principal))
            }
            PostProvidersOauthAttemptsIdPaste => {
                let id = &parts[4];
                let caller = match caller() {
                    Ok(c) => c,
                    Err(refusal) => return refusal,
                };
                let payload = parse_json(body);
                oauth_result(oauth.paste(
                    providers,
                    pricing,
                    id,
                    &caller.principal,
                    payload["redirect"].as_str().unwrap_or(""),
                ))
            }
            GetProvidersOauthSettings => oauth_result(provider_oauth::settings(providers)),
            PutProvidersOauthSettingsClaude => {
                if let Err(refusal) = caller() {
                    return refusal;
                }
                let Some(allowed) = parse_json(body)["enabled"].as_bool() else {
                    return bad("Specify whether unofficial Claude sign-in is enabled.");
                };
                oauth_result(
                    providers
                        .set_claude_oauth_allowed(allowed)
                        .map(|_| json!({"enabled":allowed})),
                )
            }
            PutProvidersOauthAppsPreset => {
                let preset = &parts[4];
                if let Err(refusal) = caller() {
                    return refusal;
                }
                let Ok(input) = serde_json::from_str(body) else {
                    return bad("Invalid OAuth app settings.");
                };
                oauth_result(provider_oauth::configure(providers, preset, input))
            }
            DeleteProvidersIdOauth => {
                let id = &parts[2];
                if let Err(refusal) = caller() {
                    return refusal;
                }
                oauth_result(oauth.sign_out(providers, id))
            }
            PutPhoneGitCredential => {
                if !self.controller.on_phone() {
                    return not_found("not found");
                }
                let value = parse_json(body);
                self.controller
                    .save_phone_git_credential(&value)
                    .map_or_else(|err| bad(&err), |()| ok(json!({"stored":true})))
            }
            PostCardsCardPublishBranch => {
                if !self.controller.on_phone() {
                    return not_found("not found");
                }
                let card = &parts[2];
                self.controller
                    .publish_phone_branch(card, &parse_json(body))
                    .map_or_else(|err| bad(&err), ok)
            }
            PostGoalsIdRun => {
                let action = &parts[3];
                let id = &parts[2];
                let principal =
                    token.and_then(|token| self.controller.auth.session(token).ok().flatten());
                let author = principal
                    .as_ref()
                    .map(|principal| principal.name.as_str())
                    .unwrap_or("operator");
                match crate::goals::operator(&self.controller, id, action, body, author) {
                    Ok(value) => ok(value),
                    Err(err) => bad(&err),
                }
            }
        }
    }

    fn provider_oauth_caller(
        &self,
        token: Option<&str>,
    ) -> Result<crate::provider_oauth::Caller, (u16, String)> {
        let refusal = || {
            (
                401,
                json!({"error":"Sign in as an operator to manage provider sign-in."}).to_string(),
            )
        };
        let token = token.ok_or_else(refusal)?;
        let store = &self.controller.auth;
        let principal = store
            .session(token)
            .map_err(|_| refusal())?
            .ok_or_else(refusal)?;
        if principal.role < crate::auth::Role::Operator {
            let refusal = (
                403,
                json!({"error":"The operator role is required."}).to_string(),
            );
            return Err(refusal);
        }
        Ok(crate::provider_oauth::Caller {
            principal: principal.id,
            session: token.into(),
            auth: store.clone(),
        })
    }

    fn standalone_schedule(&self, id: &str) -> Result<(), String> {
        match self.controller.schedules.get(id)?.map(|s| s.target) {
            Some(crate::scheduler::ScheduleTarget::Goal { .. }) => {
                Err("Manage heartbeat schedules in Goals.".into())
            }
            Some(crate::scheduler::ScheduleTarget::Recipe { .. }) => {
                Err("Manage recipe schedules in Recipes.".into())
            }
            Some(crate::scheduler::ScheduleTarget::HostProbe { .. }) => {
                Err("Manage host probe schedules in Hosts.".into())
            }
            _ => Ok(()),
        }
    }

    fn change_card_plan(&self, card: &str, action: &str, body: &str) -> (u16, String) {
        use crate::board::{
            plan::{Change, Draft},
            BoardError,
        };
        #[derive(serde::Deserialize)]
        struct Input {
            revision: u64,
            draft: Option<Draft>,
            comment: Option<String>,
            run: Option<bool>,
        }
        let input: Input = match serde_json::from_str(body) {
            Ok(input) => input,
            Err(err) => return bad(&err.to_string()),
        };
        let change = match action {
            "edit" => match input.draft {
                Some(draft) => Change::Edit(draft),
                None => return bad("Provide a draft with steps, files, and checks."),
            },
            "approve" => Change::Approve(input.comment),
            "reject" => Change::Reject(input.comment.unwrap_or_default()),
            _ => return not_found("not found"),
        };
        let plan = match self.controller.board.change_plan(
            card,
            input.revision,
            change,
            action == "approve" && input.run == Some(false),
        ) {
            Ok(plan) => plan,
            Err(BoardError::NotFound(err)) => return not_found(&err),
            Err(BoardError::PlanConflict(err)) => return (409, json!({"error":err}).to_string()),
            Err(err) => return bad(&err.to_string()),
        };
        let (label, comment) = match action {
            "approve" => ("Approved plan", plan.approval_comment.as_deref()),
            "reject" => ("Rejected plan", plan.comment.as_deref()),
            _ => ("Edited plan", None),
        };
        if let Some(session) = plan.session_id() {
            let text = format!(
                "{label} (revision {}).\n{}\n{}",
                plan.revision,
                comment.unwrap_or_default(),
                json!(plan.draft)
            );
            if let Err(err) = self.controller.sessions.append(session, "system", &text) {
                eprintln!("Could not record plan decision in card {card}'s transcript: {err}");
            }
        }
        if action == "edit"
            || (action == "approve" && input.run == Some(false))
            || (action == "reject" && plan.recipe_gate().is_some())
        {
            return ok(json!(plan));
        }
        match self.controller.auto_run_card(card, 3) {
            Ok(outcome) => ok(json!(outcome)),
            // The decision is already durable. If the controller cannot run
            // it now, the operator can retry from Ready without reapproving.
            Err(err) => ok(json!({"status":plan.state, "error":err})),
        }
    }

    fn handle_best_of(
        &self,
        operation: crate::server::routes::BestOf,
        card: &str,
        batch: Option<&str>,
        body: &str,
    ) -> (u16, String) {
        use crate::board::BoardError;
        use crate::server::routes::BestOf::*;
        let controller = &self.controller;
        let result = match operation {
            GetCardsCardBestOf => crate::best_of::view(controller, card, batch).map(|v| (200, v)),
            PostCardsCardBestOf => {
                let input = match serde_json::from_str(body) {
                    Ok(input) => input,
                    Err(e) => return bad(&e.to_string()),
                };
                crate::best_of::start(controller, card, input).map(|v| (202, v))
            }
            PostCardsCardBestOfPick => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Pick {
                    attempt_id: String,
                    confirmation: Option<String>,
                }
                let pick: Pick = match serde_json::from_str(body) {
                    Ok(input) => input,
                    Err(e) => return bad(&e.to_string()),
                };
                controller
                    .board
                    .pick_best_of(card, &pick.attempt_id, pick.confirmation.as_deref())
                    .and_then(|token| match token {
                        Some(token) => Ok(json!({"confirmation":token})),
                        None => crate::best_of::view(controller, card, None),
                    })
                    .map(|v| (200, v))
            }
        };
        match result {
            Ok((code, v)) => (code, v.to_string()),
            Err(BoardError::NotFound(e)) => not_found(&e),
            Err(BoardError::ReviewConflict(e)) => (409, json!({"error":e}).to_string()),
            Err(e) => bad(&e.to_string()),
        }
    }

    fn handle_review(
        &self,
        operation: crate::server::routes::Review,
        card: &str,
        action: &str,
        rest: &[&str],
        body: &str,
        token: Option<&str>,
    ) -> (u16, String) {
        use crate::board::{review::Reviewer, BoardError};
        use crate::policy::Policy;
        use crate::server::routes::Review::*;
        let board = &self.controller.board;
        let actor = match token
            .map(|token| self.controller.auth.session(token))
            .transpose()
        {
            Ok(actor) => actor.flatten(),
            Err(err) => return (500, json!({"error": err}).to_string()),
        };
        let actor = match actor.as_ref() {
            Some(actor) => Reviewer {
                id: &actor.id,
                name: &actor.name,
            },
            None if !self.auth_required() => Reviewer {
                id: "local-operator",
                name: "operator",
            },
            None => return (401, json!({"error": "sign in required"}).to_string()),
        };
        let result = match operation {
            PostCardsCardReviewRun => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct RunReview {
                    attempt_id: String,
                    candidate_revision: String,
                    publish_policy: String,
                    credential_confirmation: Option<String>,
                    retry_session_id: Option<String>,
                }
                let request: RunReview = match serde_json::from_str(body) {
                    Ok(request) => request,
                    Err(err) => return bad(&err.to_string()),
                };
                if request.attempt_id.is_empty()
                    || request.candidate_revision.is_empty()
                    || Policy::from_key(&request.publish_policy).is_none()
                {
                    return bad("Select a verified candidate and a valid publication policy.");
                }
                if self.controller.on_phone() {
                    return bad("Run the reviewer on a desktop controller.");
                }
                self.controller
                    .run_review_as(
                        card,
                        &request.attempt_id,
                        &request.candidate_revision,
                        &request.publish_policy,
                        actor.id,
                        request.credential_confirmation.as_deref(),
                        request.retry_session_id.as_deref(),
                    )
                    .map(|response| {
                        if response.get("credential_warning").is_some() {
                            (409, response.to_string())
                        } else {
                            ok(response)
                        }
                    })
                    .map_err(BoardError::ReviewConflict)
            }
            GetCardsCardReviewComments => board.review_state(card).map(|mut state| {
                if self.controller.on_phone() {
                    state["phone_branch"] =
                        json!(self.controller.phone_branch_status(card, &state));
                }
                ok(state)
            }),
            PostCardsCardReviewComments => {
                let new = match serde_json::from_str(body) {
                    Ok(new) => new,
                    Err(err) => return bad(&err.to_string()),
                };
                board
                    .add_review_comment(card, new, actor)
                    .map(|row| (201, json!(row).to_string()))
            }
            PatchCardsCardReviewCommentsId => {
                let id = &rest[0];
                let patch = match serde_json::from_str(body) {
                    Ok(patch) => patch,
                    Err(err) => return bad(&err.to_string()),
                };
                board
                    .update_review_comment(card, id, patch, actor)
                    .map(|row| ok(json!(row)))
            }
            DeleteCardsCardReviewCommentsId => {
                let id = &rest[0];
                board
                    .delete_review_comment(card, id, actor)
                    .map(|()| ok(json!({"deleted": true})))
            }
            PostCardsCardReviewRequestChanges => {
                #[derive(serde::Deserialize)]
                struct Decision {
                    attempt_id: Option<String>,
                    publish_policy: Option<String>,
                    secondary_publication: Option<crate::forge_upstreams::publication::Selection>,
                    summary: Option<String>,
                    note: Option<String>,
                }
                let decision: Decision =
                    match serde_json::from_str(if body.trim().is_empty() { "{}" } else { body }) {
                        Ok(decision) => decision,
                        Err(err) => return bad(&err.to_string()),
                    };
                let expected_attempt = decision.attempt_id.as_deref();
                if action == "request-changes" {
                    if decision.secondary_publication.is_some() {
                        return bad("Only an approval can select a publication target.");
                    }
                    let auto_run = match self.controller.overrides.get(card) {
                        Ok(row) => row.is_some_and(|row| row.auto_run),
                        Err(err) => return bad(&err.to_string()),
                    };
                    board.request_review_changes(
                        card,
                        decision.summary.as_deref().unwrap_or_default(),
                        expected_attempt,
                        actor,
                        auto_run,
                    )
                } else {
                    if self.controller.on_phone()
                        && board.publication_mode(&board.card(card).map_or(String::new(), |row| row.project_id))
                            .is_ok_and(|mode| mode != Policy::PatchOnly)
                    {
                        return bad("Select Patch only to approve on this phone. Use Publish branch to send the approved commit.");
                    }
                    let expected_policy = match decision.publish_policy.as_deref() {
                        Some(key) => match Policy::from_key(key) {
                            Some(mode) => Some(mode),
                            None => return bad("unknown publish_policy"),
                        },
                        None => None,
                    };
                    if let Some(selection) = decision.secondary_publication {
                        let project = match board.card(card).and_then(|c| board.project(&c.project_id)) {
                            Ok(project) => project,
                            Err(error) => return bad(&error.to_string()),
                        };
                        let (approved, destination) = match self.controller.resolve_publication_target(&project, &selection) {
                            Ok(target) => target,
                            Err(error) => return bad(&error),
                        };
                        board.approve_destination(card, decision.note.as_deref().unwrap_or_default(),
                            expected_attempt, expected_policy, actor, Some(destination), Some(approved))
                    } else {
                        board.approve_review(card, decision.note.as_deref().unwrap_or_default(),
                            expected_attempt, expected_policy, actor)
                    }
                }
                .map(|card| ok(self.card_payload(&card)))
            }
        };
        result.unwrap_or_else(|err| match err {
            BoardError::NotFound(_) => not_found(&err.to_string()),
            BoardError::ReviewConflict(_) => (409, json!({"error": err.to_string()}).to_string()),
            BoardError::ReviewForbidden(_) => (403, json!({"error": err.to_string()}).to_string()),
            _ => bad(&err.to_string()),
        })
    }

    #[cfg(target_os = "linux")]
    fn workstation_sandbox(&self, project: &str) -> Result<crate::sandbox::Sandbox, String> {
        let settings = self
            .controller
            .board
            .project_settings(project)
            .map_err(|err| err.to_string())?;
        Ok(crate::sandbox::Sandbox {
            settings,
            state_dir: Some(self.controller.dir.clone()),
            project: Some(project.to_string()),
            read_only: false,
            environment: None,
            ..Default::default()
        })
    }

    fn environment_route(
        &self,
        operation: crate::server::routes::Environment,
        method: &str,
        project: &str,
        rest: &[&str],
        body: &str,
    ) -> (u16, String) {
        use crate::server::routes::Environment::*;
        let controller = &self.controller;
        let row = match controller.board.project(project) {
            Ok(row) => row,
            Err(error) => return not_found(&error.to_string()),
        };
        let store = &controller.environments;
        let result = match operation {
            GetProjectsProjectEnvironment => {
                return self.environment_selection(method, project, project, body);
            }
            GetProjectsProjectEnvironments => store.list(project).map(|rows| json!(rows)),
            GetProjectsProjectEnvironmentsSecretRefs => controller
                .secrets
                .named_refs(project)
                .map(|refs| json!(refs)),
            PostProjectsProjectEnvironments => {
                let definition = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(error) => return bad(&error.to_string()),
                };
                return match store.save(project, rest.first().copied(), definition) {
                    Ok(row) if method == "POST" => (201, json!(row).to_string()),
                    Ok(row) => ok(json!(row)),
                    Err(error) => bad(&error),
                };
            }
            PostProjectsProjectEnvironmentsIdRebuild => {
                let id = &rest[0];
                let Some(directory) = row.directory else {
                    return bad("Enroll a project checkout before you build an environment.");
                };
                let settings = match controller.board.project_settings(project) {
                    Ok(settings) => settings,
                    Err(error) => return bad(&error.to_string()),
                };
                let sandbox = crate::sandbox::Sandbox {
                    state_dir: Some(controller.dir.clone()),
                    ..Default::default()
                };
                sandbox
                    .checked_root(std::path::Path::new(&directory))
                    .and_then(|root| {
                        store
                            .rebuild(
                                project,
                                id,
                                &root,
                                &settings,
                                &crate::resource_guard::Scope::new(
                                    controller.resources.clone(),
                                    id,
                                    None,
                                    None,
                                ),
                            )
                            .map(|()| json!({"built":true}))
                    })
            }
        };
        match result {
            Ok(value) => ok(value),
            Err(error) => bad(&error),
        }
    }

    fn environment_selection(
        &self,
        method: &str,
        project: &str,
        scope: &str,
        body: &str,
    ) -> (u16, String) {
        let store = &self.controller.environments;
        let selected = || -> Result<Value, String> {
            if method == "PUT" {
                let input: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
                let id = match input.get("environment_id") {
                    Some(Value::Null) => None,
                    Some(Value::String(id)) => Some(id.as_str()),
                    _ => {
                        return Err(
                            "Choose an environment or use null to clear the selection.".into()
                        )
                    }
                };
                store.select(project, scope, id)?;
            }
            let id = store.selection(scope)?;
            if scope == project {
                Ok(json!({"environment_id":id}))
            } else {
                Ok(json!({
                    "environment_id":id, "project_environment_id":store.selection(project)?,
                    "last_run":store.latest_run(scope)?,
                }))
            }
        };
        match selected() {
            Ok(value) => ok(value),
            Err(error) => bad(&error),
        }
    }

    /// PNG bytes of a browser screenshot. Only ids of the shape the browser
    /// writes (shot-<uuid>) are accepted, so no path can be named.
    pub fn screenshot(&self, id: &str) -> Option<Vec<u8>> {
        let uuid = id.strip_prefix("shot-")?;
        uuid::Uuid::parse_str(uuid).ok()?;
        if uuid.len() != 36 {
            return None;
        }
        std::fs::read(
            self.controller
                .dir
                .join("screenshots")
                .join(format!("{id}.png")),
        )
        .ok()
    }

    /// Sign-in is on when the environment forces it or an owner switched it
    /// on from the panel.
    fn auth_required(&self) -> bool {
        self.require_auth
            || self.controller.auth.required().unwrap_or(true)
            || self.controller.hosts.enrolled().unwrap_or(true)
            || self.ssh_profiles_enrolled().unwrap_or(true)
    }

    /// The session and role check every route shares, streamed or not.
    fn authorize(
        &self,
        method: &str,
        route: &str,
        token: Option<&str>,
    ) -> Result<(), (u16, String)> {
        let parts: Vec<_> = route.trim_matches('/').split('/').collect();
        self.authorize_route(routes::find(method, route, &parts), route, token)
    }

    fn authorize_route(
        &self,
        entry: Option<&routes::Route>,
        path: &str,
        token: Option<&str>,
    ) -> Result<(), (u16, String)> {
        if entry.is_some_and(|entry| entry.allows_anonymous(path)) {
            return Ok(());
        }
        // Native control is only dispatched through the launch-header gate.
        if entry.is_some_and(|route| route.access == routes::Access::NativeLaunchCredential) {
            return Err((
                403,
                json!({"error":"native launch credential required"}).to_string(),
            ));
        }
        // Once an owner exists, only an owner sets passwords, with sign-in on
        // or off. The first owner comes from the setup route.
        let signed_in = entry.is_some_and(|route| {
            route.requires_sign_in
                || (route.method == "POST"
                    && route.path == "/api/auth/password"
                    && self.controller.auth.has_owner().unwrap_or(true))
        });
        // Without sign-in, any local process can get the loopback proof.
        if entry.is_some_and(|route| route.path.starts_with("/api/root-requests"))
            && !self.auth_required()
        {
            return Err((
                403,
                json!({"error": crate::root_access::SIGN_IN_FIRST}).to_string(),
            ));
        }
        if !signed_in && !self.auth_required() {
            let area = entry.and_then(|route| route.path.split('/').nth(2));
            if matches!(area, Some("hosts" | "runbooks" | "export"))
                && entry
                    .and_then(routes::Route::required_role)
                    .is_some_and(|role| role >= crate::auth::Role::Operator)
            {
                if area == Some("export") {
                    return Err((
                        403,
                        json!({"error":"Turn on sign-in before exporting training data."})
                            .to_string(),
                    ));
                }
                return Err((403, json!({"error":"Turn on sign-in in Control Center, Access, before managing hosts."}).to_string()));
            }
            return Ok(());
        }
        let principal = match token {
            Some(token) => self
                .controller
                .auth
                .session(token)
                .map_err(|err| (500, json!({"error": err}).to_string()))?,
            None => None,
        };
        let Some(principal) = principal else {
            return Err((401, json!({"error": "sign in required"}).to_string()));
        };
        let Some(needed) = entry.and_then(routes::Route::required_role) else {
            return Ok(());
        };
        if principal.role < needed {
            return Err((
                403,
                json!({
                    "error": format!("the {} role is required", needed.key()),
                    "required": needed.key(),
                    "role": principal.role.key(),
                })
                .to_string(),
            ));
        }
        Ok(())
    }

    /// Auth routes that need the caller's session token.
    fn handle_auth(
        &self,
        operation: routes::Auth,
        parts: &[&str],
        body: &str,
        token: Option<&str>,
    ) -> (u16, String) {
        use routes::Auth::*;
        let auth = &self.controller.auth;
        let me = token.and_then(|token| auth.session(token).ok().flatten());
        let payload = || serde_json::from_str::<Value>(body).unwrap_or(json!({}));
        match operation {
            GetAuthState => ok(json!({
                "required": self.auth_required(),
                "env_forced": self.require_auth,
                "has_users": auth.has_users().unwrap_or(false),
                "principal": me,
                "route_hints": me.as_ref().map(|me| routes::role_hints(me.role)),
            })),
            PostAuthSetup => {
                let payload = payload();
                let Some(_check) = self.password_checks.enter() else {
                    return password_checks_busy();
                };
                match auth.setup_owner(
                    payload["name"].as_str().unwrap_or(""),
                    payload["password"].as_str().unwrap_or(""),
                ) {
                    Ok(Some(session)) => ok(json!(session)),
                    Ok(None) => (
                        409,
                        json!({"error": "setup is closed: a user already exists"}).to_string(),
                    ),
                    Err(err) => bad(&err),
                }
            }
            PostAuthLink => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Issue {
                    name: String,
                    role: crate::auth::Role,
                    reset: bool,
                }
                let Ok(issue) = serde_json::from_str::<Issue>(body) else {
                    return bad("Expected a name, role and reset flag.");
                };
                match self.controller.issue_account_link(
                    token.unwrap_or_default(),
                    &issue.name,
                    issue.role,
                    issue.reset,
                ) {
                    Ok(link) => ok(json!({"link":link})),
                    Err(error) => bad(&error),
                }
            }
            PostAuthRedeem => {
                let data = payload();
                let (Some(link), Some(password)) =
                    (data["link"].as_str(), data["password"].as_str())
                else {
                    return bad("Expected a link and a new password.");
                };
                let Some(_check) = self.password_checks.enter() else {
                    return password_checks_busy();
                };
                match self.controller.redeem_account_link(link, password) {
                    Ok(()) => ok(json!({"redeemed":true})),
                    Err(error) if error == crate::auth::SHORT_PASSWORD => bad(&error),
                    Err(_) => bad("This link or password is not valid."),
                }
            }
            GetAuthLinks => match auth.pending_links(token.unwrap_or_default()) {
                Ok(links) => ok(json!(links)),
                Err(error) => bad(&error),
            },
            DeleteAuthLink => match self
                .controller
                .revoke_account_link(token.unwrap_or_default(), parts[3])
            {
                Ok(true) => ok(json!({"revoked":true})),
                Ok(false) => not_found("Link not found."),
                Err(error) => bad(&error),
            },
            PostAuthLogout => {
                if let Some(token) = token {
                    if let Ok(Some(principal)) = auth.session(token) {
                        self.controller.root.forget_user(&principal.name);
                    }
                    if auth.revoke(token).is_err() {
                        return (
                            500,
                            json!({"error":"Could not revoke the session."}).to_string(),
                        );
                    }
                }
                ok(json!({"signed_out": true}))
            }
            PutAuthSettings => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Settings {
                    required: bool,
                }
                let Ok(Settings { required }) = serde_json::from_str(body) else {
                    return bad("Supply only required: true or false.");
                };
                if !required && self.require_auth {
                    return (
                        409,
                        json!({"error": "ENTROPY_REQUIRE_AUTH forces sign-in on"}).to_string(),
                    );
                }
                if !required && self.controller.hosts.enrolled().unwrap_or(true) {
                    return (
                        409,
                        json!({"error":"Sign-in stays on while hosts are enrolled."}).to_string(),
                    );
                }
                if !required && self.ssh_profiles_enrolled().unwrap_or(true) {
                    return (
                        409,
                        json!({"error":"Sign-in stays on while SSH profiles are enrolled."})
                            .to_string(),
                    );
                }
                if !required && auth.has_owner().unwrap_or(true) {
                    match me.as_ref().map(|me| me.role) {
                        Some(crate::auth::Role::Owner) => {}
                        Some(_) => {
                            return (
                                403,
                                json!({"error":"the owner role is required"}).to_string(),
                            );
                        }
                        None => return (401, json!({"error":"sign in required"}).to_string()),
                    }
                }
                let refusal = (!required)
                    .then(|| self.listen_address.get())
                    .flatten()
                    .and_then(|address| self.open_listen_refusal(*address));
                if let Some(error) = refusal {
                    return (409, json!({ "error": error }).to_string());
                }
                match auth.set_required(required) {
                    Ok(()) => ok(json!({"required": self.auth_required()})),
                    Err(err) => (409, json!({"error": err}).to_string()),
                }
            }
            GetAuthUsers => match auth.principals() {
                Ok(users) => ok(json!(users)),
                Err(err) => bad(&err),
            },
            DeleteAuthUsersName => {
                let name = &parts[3];
                let name = percent_decode(name);
                self.controller.root.forget_user(&name);
                match auth.remove_principal(&name) {
                    Ok(true) => ok(json!({"removed": name})),
                    Ok(false) => not_found(&name),
                    Err(err) => (409, json!({"error": err}).to_string()),
                }
            }
            PatchAuthUsersNameRole => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct RoleUpdate {
                    role: crate::auth::Role,
                }
                let Ok(update) = serde_json::from_str::<RoleUpdate>(body) else {
                    return bad("Supply only a role: viewer, operator, admin, or owner.");
                };
                self.controller.root.forget_user(&percent_decode(parts[3]));
                match auth.set_role(&percent_decode(parts[3]), update.role) {
                    Ok(Some(principal)) => ok(json!(principal)),
                    Ok(None) => not_found("User not found."),
                    Err(err) if err == crate::auth::LAST_OWNER_DEMOTION => {
                        (409, json!({"error": err}).to_string())
                    }
                    Err(err) => (500, json!({"error": err}).to_string()),
                }
            }
        }
    }

    pub fn handle(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        self.handle_with_auth(method, path, body, None)
    }

    /// Streamed chat as server-sent events. Frames: `thinking` and `delta`
    /// carry JSON strings as they arrive; `harness_notice` carries a display
    /// record (also stored under that role for recorded sessions); `done`
    /// carries the full chat response (the same JSON as POST /api/chat);
    /// `error` carries a message when the request itself was refused.
    pub fn stream_chat(&self, body: &str, emit: &mut dyn FnMut(&str)) -> Result<(), String> {
        let frame = |event: &str, data: &Value| format!("event: {event}\ndata: {data}\n\n");
        let payload: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(err) => {
                emit(&frame("error", &json!(err.to_string())));
                return Err(err.to_string());
            }
        };
        let attachments = match self.chat_attachments(&payload) {
            Ok(records) => records,
            Err(err) => {
                emit(&frame("error", &json!(err)));
                return Err(err);
            }
        };
        self.stream_chat_with(&payload, &attachments, None, emit)
    }

    fn chat_attachments(&self, payload: &Value) -> Result<Vec<ChatAttachment>, String> {
        let Some(ids) = payload.get("attachment_ids") else {
            return Ok(Vec::new());
        };
        let ids: Vec<String> = serde_json::from_value(ids.clone())
            .map_err(|_| "attachment_ids must be an array of strings".to_string())?;
        self.controller.resolve_chat_attachments(&ids)
    }

    fn stream_chat_with(
        &self,
        payload: &Value,
        attachments: &[ChatAttachment],
        editor: Option<crate::editor_chat::Capabilities>,
        emit: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        let frame = |event: &str, data: &Value| format!("event: {event}\ndata: {data}\n\n");
        let selection = match chat_selection(payload) {
            Ok(selection) => selection,
            Err(err) => {
                emit(&frame("error", &json!(err)));
                return Err(err.into());
            }
        };
        let created = (|| -> Result<_, String> {
            Ok(
                if payload["session_id"].as_str().is_none() && payload["record_session"] == true {
                    let project = payload["project_id"].as_str().unwrap_or("");
                    self.controller
                        .board
                        .project(project)
                        .map_err(|err| err.to_string())?;
                    let profile = self.controller.active_profile(
                        project,
                        payload["profile_id"]
                            .as_str()
                            .unwrap_or(crate::profiles::GENERAL),
                    )?;
                    let agent = self.controller.profile_agent(&profile)?;
                    Some(
                        self.controller
                            .sessions
                            .create_profile(&agent.name, project, "Operator chat", &profile.id)
                            .map_err(|err| err.to_string())?,
                    )
                } else {
                    None
                },
            )
        })();
        let created = match created {
            Ok(session) => session,
            Err(error) => {
                emit(&frame("error", &json!(error)));
                return Err(error);
            }
        };
        let mut forward = |event: crate::chat_model::ChatEvent| emit(&event.sse_frame());
        let editor = editor.map(|caps| crate::editor_chat::Editor {
            caps,
            requests: &self.editor_requests,
        });
        let result = self.controller.chat_with_kind(
            payload["project_id"].as_str().unwrap_or(""),
            payload["session_id"]
                .as_str()
                .or_else(|| created.as_ref().map(|session| session.id.as_str())),
            payload["input"].as_str().unwrap_or(""),
            selection,
            attachments,
            Some(&mut forward),
            crate::usage::UsageKind::Chat,
            payload["profile_id"].as_str(),
            editor.as_ref(),
        );
        match result {
            Ok(mut response) => {
                if let Some(session) = created {
                    response.session_id = Some(session.id);
                }
                emit(&frame("done", &json!(response)));
                Ok(())
            }
            Err(err) => {
                emit(&frame("error", &json!(err)));
                Err(err)
            }
        }
    }

    fn transcript_approval_states(
        &self,
        session: &str,
        entries: &mut [crate::sessions::TranscriptEntry],
    ) {
        for entry in entries {
            let Some(mut info) = Self::transcript_approval(entry) else {
                continue;
            };
            let Some(id) = info["request_id"].as_str() else {
                continue;
            };
            if let Ok(Some((state, remembered))) = self
                .controller
                .permissions
                .transcript_decision(Self::approval_session(&info, session), id)
            {
                info["state"] = json!(state);
                info["remembered"] = json!(remembered);
            }
            info["transcript_session"] = json!(session);
            if let Some(obj) = info.as_object_mut() {
                obj.remove("approval_session");
                obj.remove("review");
            }
            entry.text = info.to_string();
        }
    }

    fn transcript_approval(entry: &crate::sessions::TranscriptEntry) -> Option<Value> {
        if entry.role != "tool_approval" {
            return None;
        }
        serde_json::from_str::<Value>(&entry.text)
            .ok()
            .filter(Value::is_object)
    }

    fn approval_session<'a>(info: &'a Value, transcript: &'a str) -> Option<&'a str> {
        info.get("approval_session")
            .map_or(Some(transcript), Value::as_str)
    }

    fn card_action(&self, card_id: &str, action: &str) -> (u16, String) {
        let result = match action {
            "ready" => self.controller.board.ready(card_id),
            "pause" => self.controller.board.pause(card_id),
            "cancel" => self.controller.cancel_card(card_id),
            "resume" => self.controller.board.resume(card_id),
            "review" => self.controller.board.request_review(card_id),
            "done" => self.controller.board.mark_done(card_id),
            _ => return bad("unknown action"),
        };
        match result.and_then(|card| self.controller.end_moved_card(card)) {
            Ok(card) => {
                if matches!(action, "pause" | "cancel") {
                    if let Err(error) = self.controller.stop_card_sessions(card_id) {
                        return bad(&error);
                    }
                }
                ok(self.card_payload(&card))
            }
            Err(err) => bad(&err.to_string()),
        }
    }

    /// Serve HTTP until the process is stopped. Each request runs on its own
    /// thread, so a streamed chat answer never blocks other requests. The
    /// maintenance sweep runs on its own thread once a minute.
    pub fn serve(self: &Arc<Self>, addr: &str) -> Result<(), String> {
        let server = tiny_http::Server::http(addr).map_err(|e| e.to_string())?;
        self.serve_bound(server)
    }

    /// The check that runs for a project, when one runs at all.
    fn check_command(&self, project_id: &str) -> Option<String> {
        let settings = self.controller.board.project_settings(project_id).ok()?;
        let project = self.controller.board.project(project_id).ok()?;
        let root = self.controller.workspace_root(&project).ok().flatten()?;
        crate::verifier::running_check(&settings, &root).map(str::to_owned)
    }

    fn card_with_forge_wait(&self, card: &crate::board::Card) -> Value {
        let forge_unread = self.controller.forge.feed_unread(&card.id).ok();
        let mut view = self.card_payload(card);
        if self.controller.on_phone() {
            view["phone_workspace_notice"] = json!(crate::platform::PHONE_WORKSPACE_NOTICE);
        }
        if let Ok(Some(assignment)) = self.controller.board.child_assignment(&card.id) {
            view["parent_id"] = json!(assignment.parent_id);
            view["owner"] = json!(assignment.spec.owner);
            view["body"] = json!(crate::delegation::card_description(card));
        }
        if let Ok(Some(row)) = self.controller.board.publication(&card.id) {
            view["publish"] = row.summary();
        }
        if card.status == crate::board::CardStatus::Blocked {
            if let Ok(Some(intent)) = self.controller.board.model_phase_wait(&card.id) {
                if let Ok(handoff) = serde_json::from_str::<crate::card_run::PhaseHandoff>(&intent)
                {
                    view["waiting_on_model"] =
                        json!({"phase": handoff.phase, "model": handoff.model.model});
                }
            }
            match self.controller.board.active_forge_block(&card.id) {
                Ok(Some((kind, data))) if kind == "waiting_on_forge" => {
                    if let Ok(wait) = serde_json::from_str::<crate::forge_wait::Parked>(&data) {
                        view["waiting_on_forge"] = wait.tool_result();
                    }
                }
                Ok(Some((_, reason))) => view["forge_block_reason"] = json!(reason),
                _ => {}
            }
        }
        let checking = card.status == crate::board::CardStatus::Running
            && self
                .controller
                .board
                .checking(&card.id)
                .unwrap_or_else(|error| {
                    eprintln!("Could not read the run stage of card {}: {error}", card.id);
                    false
                });
        if checking {
            if let Some(command) = self.check_command(&card.project_id) {
                view["checking"] = json!({"command": command});
            }
        }
        if let Some(count) = forge_unread.filter(|count| *count > 0) {
            view["forge_unread"] = json!(count);
        }
        view
    }

    fn card_payload(&self, card: &crate::board::Card) -> Value {
        let mut view = json!(card);
        if let Ok(fields) = self.controller.board.agent_card_fields(&card.id) {
            if !fields.labels.is_empty() {
                view["labels"] = json!(fields.labels);
            }
            if !fields.acceptance_checks.is_empty() {
                view["acceptance_checks"] = json!(fields.acceptance_checks);
            }
        }
        if let Ok(moves) = self.controller.board.card_moves(card) {
            view["allowed_moves"] = json!(moves.allowed_moves);
            view["allowed_actions"] = json!(moves.allowed_actions);
        }
        if self
            .controller
            .board
            .auto_dispatch_held(&card.id)
            .unwrap_or(false)
        {
            view["auto_dispatch_hold"] = json!(true);
        }
        view
    }

    /// Serve on a socket that has already been bound, including an OS-assigned port.
    pub fn serve_bound(self: &Arc<Self>, server: tiny_http::Server) -> Result<(), String> {
        if let Some(address) = server.server_addr().to_ip() {
            self.check_listen(address)?;
        }
        self.controller.start_codex_refresh();
        if self.push_relay.is_some() {
            let api = Arc::downgrade(self);
            let mut timer = TimerThread::new("push dispatch");
            std::thread::spawn(move || loop {
                let Some(api) = api.upgrade() else { break };
                timer.pass(&api.controller, || {
                    if api.dispatch_push().is_err() {
                        eprintln!("Push dispatch could not finish.");
                    }
                });
                drop(api);
                std::thread::sleep(std::time::Duration::from_secs(5));
            });
        }
        // The first agent run shares this warmup. Health never waits for it.
        let warmup = self.controller.clone();
        std::thread::spawn(move || warmup.prepare_worker_sandbox());
        if let Some(address) = server.server_addr().to_ip() {
            self.controller.browser.set_controller_address(address);
            let _ = self.listen_address.set(address);
        }
        if !self.controller.on_phone() {
            self.controller.start_messaging();
        }
        let sweeper = Arc::clone(self);
        let queue = Arc::clone(&self.controller);
        let mut timer = TimerThread::new("queue drain");
        std::thread::spawn(move || loop {
            timer.pass(&queue, || {
                if !queue.on_phone() || queue.phone_runs.accepts() {
                    if let Err(err) = queue.spawn_queued_workers() {
                        eprintln!("queue drain failed: {err}");
                    }
                }
            });
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
        let triage = Arc::clone(&self.controller);
        let mut timer = TimerThread::new("automatic triage");
        std::thread::spawn(move || loop {
            timer.pass(&triage, || {
                if triage.sweep_auto_triage().is_err() {
                    eprintln!("Automatic triage could not process its queue.");
                }
            });
            std::thread::sleep(std::time::Duration::from_secs(60));
        });
        let work = Arc::clone(&self.controller);
        let mut timer = TimerThread::new("automatic work");
        std::thread::spawn(move || loop {
            timer.pass(&work, || {
                if work.sweep_auto_work().is_err() {
                    eprintln!("Automatic project work could not process its queue.");
                }
            });
            std::thread::sleep(std::time::Duration::from_secs(15));
        });
        let review = Arc::clone(&self.controller);
        let mut timer = TimerThread::new("automatic review");
        std::thread::spawn(move || loop {
            timer.pass(&review, || {
                if review.sweep_auto_review().is_err() {
                    eprintln!("Automatic review could not process its queue.");
                }
            });
            std::thread::sleep(std::time::Duration::from_secs(15));
        });
        let publisher = Arc::clone(&self.controller);
        if !self.controller.on_phone() {
            let mut timer = TimerThread::new("publication");
            std::thread::spawn(move || loop {
                timer.pass(&publisher, || {
                    if let Err(err) = publisher.sweep_publications(chrono::Utc::now()) {
                        eprintln!("publish sweep failed: {err}");
                    }
                });
                std::thread::sleep(std::time::Duration::from_secs(5));
            });
        }
        let feed = Arc::clone(&self.controller);
        let mut timer = TimerThread::new("forge activity");
        std::thread::spawn(move || loop {
            timer.pass(&feed, || {
                if let Err(err) = feed.sweep_forge_feed(chrono::Utc::now()) {
                    eprintln!("forge activity sweep failed: {err}");
                }
            });
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
        let upkeep = self.controller.clone();
        let mut timer = TimerThread::new("operator upkeep");
        std::thread::spawn(move || loop {
            timer.pass(&upkeep, || {
                if let Err(err) = upkeep.sweep_user_upkeep() {
                    eprintln!("operator upkeep failed: {err}");
                }
            });
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
        // Documentation cache jobs: recover dead workers, then run queued
        // fetch, refresh and index jobs. One job at a time, like the
        // schedule sweep.
        let docs = self.controller.clone();
        let mut timer = TimerThread::new("documentation jobs");
        std::thread::spawn(move || loop {
            timer.pass(&docs, || {
                if let Err(err) = docs.sweep_docs_jobs() {
                    eprintln!("docs job sweep failed: {err}");
                }
                if let Err(err) = docs.sweep_handbooks() {
                    eprintln!("handbook refresh sweep failed: {err}");
                }
            });
            std::thread::sleep(std::time::Duration::from_secs(15));
        });
        if self.controller.event_log.enabled() {
            let event_memory = self.controller.clone();
            let mut timer = TimerThread::new("event memory");
            std::thread::spawn(move || loop {
                timer.pass(&event_memory, || {
                    if event_memory.sweep_event_memory().is_err() {
                        eprintln!("Event memory could not process an episode.");
                    }
                });
                std::thread::sleep(std::time::Duration::from_secs(2));
            });
        }
        let mut timer = TimerThread::new("maintenance");
        std::thread::spawn(move || loop {
            let controller = &sweeper.controller;
            if controller.on_phone() && !controller.phone_runs.accepts() {
                std::thread::sleep(std::time::Duration::from_secs(1));
                continue;
            }
            // Each stage has its own boundary: a stage that panics does not
            // keep the stages after it from running.
            timer.pass(controller, || {
                if let Err(err) = controller.sweep_due_schedules() {
                    eprintln!("schedule sweep failed: {err}");
                }
            });
            // Automatic card runs opted in by execution overrides.
            timer.pass(controller, || {
                if let Err(err) = controller.sweep_forge_waits(chrono::Utc::now()) {
                    eprintln!("forge wait sweep failed: {err}");
                }
            });
            timer.pass(controller, || {
                if let Err(err) = controller.auto_sweep() {
                    eprintln!("auto sweep failed: {err}");
                }
            });
            // Durable DM and channel-mention wakes become coordination turns.
            timer.pass(controller, || {
                if let Err(err) = controller.sweep_wakes() {
                    eprintln!("message wake sweep failed: {err}");
                }
            });
            // Keep 30 days of operational history; usage remains available
            // to the stats API until the operator explicitly prunes it.
            timer.pass(controller, || {
                let _ = controller.prune_operational_history(30);
            });
            timer.pass(controller, || {
                if let Err(err) = controller.checkpoints.prune(chrono::Utc::now()) {
                    eprintln!("checkpoint sweep failed: {err}");
                }
            });
            timer.pass(controller, || {
                if let Err(err) = controller.auth.prune_sessions() {
                    eprintln!("session sweep failed: {err}");
                }
            });
            timer.pass(controller, || {
                if let Err(err) = controller.messaging.prune_transfers(chrono::Utc::now()) {
                    eprintln!("transfer sweep failed: {err}");
                }
            });
            std::thread::sleep(std::time::Duration::from_secs(60));
        });
        for request in server.incoming_requests() {
            let api = Arc::clone(self);
            // Without a free thread, the request is dropped: the client gets
            // an error, and the controller continues.
            if let Err(err) = std::thread::Builder::new().spawn(move || api.respond(request)) {
                eprintln!("a request was refused, no thread is available: {err}");
            }
        }
        Ok(())
    }

    fn respond(&self, mut request: tiny_http::Request) {
        let method = format!("{:?}", request.method()).to_uppercase();
        let path = request.url().to_string();
        // OAuth callbacks have their own one-time state and an authorized
        // initiator. They can arrive from the external Android browser.
        let phone_oauth_callback = self.phone_token.is_some()
            && method == "GET"
            && path.starts_with("/api/providers/oauth/callback?");
        if let Some(address) = self.local_origin {
            let host = address.to_string();
            let origin = format!("http://{host}");
            let headers = request.headers();
            if !headers
                .iter()
                .any(|header| header.field.equiv("Host") && header.value.as_str() == host)
                || headers.iter().any(|header| {
                    (header.field.equiv("Origin") && header.value.as_str() != origin)
                        || (!phone_oauth_callback
                            && header.field.equiv("Sec-Fetch-Site")
                            && !matches!(header.value.as_str(), "same-origin" | "none"))
                })
            {
                let _ = request.respond(Response::empty(403));
                return;
            }
        }
        let route = path.split('?').next().unwrap_or(&path);
        // Every API lane passes here. Panel files are read-only and public.
        if self.panel.is_none() || route.trim_matches('/').split('/').next() == Some("api") {
            if let Some((status, error)) = self.request_refusal(&request, &method, route) {
                let text = json!({ "error": error }).to_string();
                let _ = request.respond(json_response(status, text));
                return;
            }
        }
        if let Some(secret) = &self.phone_token {
            let equal = |value: &str| {
                value.len() == secret.len()
                    && value
                        .bytes()
                        .zip(secret.bytes())
                        .fold(0, |result, (a, b)| result | (a ^ b))
                        == 0
            };
            let native = request.headers().iter().any(|header| {
                header.field.equiv("X-Entropy-Phone") && equal(header.value.as_str())
            });
            let cookie = request
                .headers()
                .iter()
                .filter(|header| header.field.equiv("Cookie"))
                .any(|header| {
                    header.value.as_str().split(';').any(|cookie| {
                        cookie
                            .trim()
                            .strip_prefix("entropy_phone=")
                            .is_some_and(equal)
                    })
                });
            let control = routes::phone_control(&method, &path);
            if (control.is_some() || (!cookie && !phone_oauth_callback)) && !native {
                let _ = request.respond(Response::empty(403));
                return;
            }
            if let Some(accepting) = control {
                let active = self
                    .controller
                    .phone_runs
                    .activity(accepting.desired_state());
                let _ = request.respond(
                    json_response(
                        200,
                        json!({
                            "active":active,
                            "sign_in_pending":self.provider_sign_ins.has_pending(),
                        })
                        .to_string(),
                    )
                    .with_header(http_header("Cache-Control", "no-store")),
                );
                return;
            }
        }
        if let Some(panel) = &self.panel {
            let route = path.split('?').next().unwrap_or(&path);
            if route.trim_matches('/').split('/').next() != Some("api") {
                panel.respond(request, route);
                return;
            }
        }
        // Scripts and the CLI send the token as a bearer header; the panel
        // sends the cookie.
        let token = guard::bearer(&request).map(str::to_string).or_else(|| {
            request
                .headers()
                .iter()
                .find(|header| header.field.equiv("Cookie"))
                .and_then(|header| {
                    header.value.as_str().split(';').find_map(|part| {
                        let (name, value) = part.trim().split_once('=')?;
                        name.eq_ignore_ascii_case("entropy_session")
                            .then(|| value.to_string())
                    })
                })
                .filter(|token| !token.is_empty())
        });
        // The interactive proof travels in its own SameSite=Strict cookie, so
        // a cross-site request never carries it and an attacker cannot read
        // it back out of a forged response.
        let proof = request
            .headers()
            .iter()
            .find(|header| {
                header
                    .field
                    .as_str()
                    .as_str()
                    .eq_ignore_ascii_case("cookie")
            })
            .and_then(|header| {
                header.value.as_str().split(';').find_map(|part| {
                    let (name, value) = part.trim().split_once('=')?;
                    if name.eq_ignore_ascii_case("entropy_interactive") {
                        Some(value.to_string())
                    } else {
                        None
                    }
                })
            })
            .filter(|proof| !proof.is_empty());
        let route = path.split('?').next().unwrap_or(&path).to_string();
        let parts: Vec<_> = route.split('/').skip(1).collect();
        let transport = self.request_transport(&request);
        let lane = routes::socket(&method, &parts);
        if let Some(Socket::PhonePatch) = lane {
            let card = parts[2];
            if !self.controller.on_phone() {
                let (status, text) = not_found("not found");
                let _ = request.respond(json_response(status, text));
                return;
            }
            let response = match self.authorize(&method, &route, token.as_deref()) {
                Err((status, text)) => json_response(status, text),
                Ok(()) => match self.controller.phone_candidate_patch(card) {
                    Ok(bytes) => Response::from_data(bytes)
                        .with_header(http_header("Content-Type", "text/x-diff"))
                        .with_header(http_header(
                            "Content-Disposition",
                            "attachment; filename=\"entropy-card.patch\"",
                        ))
                        .with_header(http_header("Cache-Control", "no-store")),
                    Err(err) => json_response(400, json!({"error":err}).to_string()),
                },
            };
            let _ = request.respond(response);
            return;
        }
        if matches!(lane, Some(Socket::Message)) {
            self.respond_to_message(request, token.as_deref());
            return;
        }
        if let Some(Socket::Transfer) = lane {
            let id = parts[2];
            self.respond_with_transfer(request, &route, id, token.as_deref());
            return;
        }
        let mut body = String::new();
        let request_parts: Vec<_> = route.trim_matches('/').split('/').collect();
        let entry = routes::find(&method, &route, &request_parts);
        if let Some(max) = entry.and_then(|entry| entry.max_body_bytes) {
            if let Err((status, text)) = self.authorize_route(entry, &route, token.as_deref()) {
                let _ = request.respond(json_response(status, text));
                return;
            }
            let mut bytes = Vec::new();
            let result = request
                .as_reader()
                .take(max as u64 + 1)
                .read_to_end(&mut bytes);
            if bytes.len() > max {
                let (status, text) = body_too_large();
                let _ = request.respond(json_response(status, text));
                return;
            }
            let Ok(text) =
                result.and_then(|_| String::from_utf8(bytes).map_err(std::io::Error::other))
            else {
                let (status, text) = bad("The request body must be valid UTF-8.");
                let _ = request.respond(json_response(status, text));
                return;
            };
            body = text;
        } else {
            // The handler refuses a caller without access. Until then, that
            // caller must not make the controller hold a large body.
            let known = entry.is_some_and(|entry| !entry.allows_anonymous(&route))
                && self
                    .authorize_route(entry, &route, token.as_deref())
                    .is_ok();
            let max = if known {
                MAX_BODY_BYTES
            } else {
                MAX_ANONYMOUS_BODY_BYTES
            };
            let mut bytes = Vec::new();
            let _ = request
                .as_reader()
                .take(max as u64 + 1)
                .read_to_end(&mut bytes);
            if bytes.len() > max {
                // A caller whose session ended must learn that, not the size.
                // Without a token the answer stays the size refusal.
                let refusal = entry
                    .filter(|entry| token.is_some() && !known && !entry.allows_anonymous(&route))
                    .and_then(|entry| {
                        self.authorize_route(Some(entry), &route, token.as_deref())
                            .err()
                    });
                let (status, text) = refusal.unwrap_or_else(body_too_large);
                let _ = request.respond(json_response(status, text));
                return;
            }
            body = String::from_utf8(bytes).unwrap_or_default();
        }
        if let Some(Socket::RunStream) = lane {
            let card = parts[2];
            if let Err((status, text)) = self.authorize("GET", &route, token.as_deref()) {
                let _ = request.respond(json_response(status, text));
            } else if let Some(stream) = self.controller.card_streams.active(card) {
                let all = self.sees_root_output(token.as_deref());
                respond_sse(request, |emit| {
                    stream.watch(&mut |frame: &str| match frame
                        .split_once("data: ")
                        .filter(|(_, data)| !all && data.contains("Root request for "))
                    {
                        Some((head, data)) => {
                            let mut value = parse_json(data.trim_end());
                            crate::root_access::hide_output(&mut value);
                            emit(&format!("{head}data: {value}\n\n"))
                        }
                        None => emit(frame),
                    })
                });
            } else {
                let _ = request.respond(Response::empty(204));
            }
            return;
        }
        if matches!(lane, Some(Socket::ChatStream)) {
            // Authorize exactly like any other route before streaming.
            if let Err((status, text)) = self.authorize("POST", &route, token.as_deref()) {
                let _ = request.respond(json_response(status, text));
                return;
            }
            let (payload, attachments, editor) = match serde_json::from_str::<Value>(&body)
                .map_err(|err| err.to_string())
                .and_then(|payload| {
                    if self.controller.on_phone() && payload.get("editor").is_some() {
                        return Err(crate::platform::PHONE_REFUSAL.into());
                    }
                    let editor = payload
                        .get("editor")
                        .map(|editor| {
                            if payload["session_id"].as_str().is_none() {
                                return Err("editor tools require a recorded session".to_string());
                            }
                            serde_json::from_value(editor.clone())
                                .map_err(|_| "invalid editor capabilities".to_string())
                        })
                        .transpose()?;
                    self.chat_attachments(&payload)
                        .map(|records| (payload, records, editor))
                }) {
                Ok(input) => input,
                Err(err) => {
                    let (status, text) = bad(&err);
                    let _ = request.respond(json_response(status, text));
                    return;
                }
            };
            respond_sse(request, |emit| {
                // Losing the browser does not stop the agent.
                let _ = self.stream_chat_with(&payload, &attachments, editor, &mut |frame| {
                    emit(frame);
                });
            });
            return;
        }
        // Browser screenshots are PNG files, served by id only after the
        // same sign-in and role check as every other read.
        if let Some(Socket::Attachment) = lane {
            let id = parts[2];
            let response = match self.authorize("GET", &route, token.as_deref()) {
                Ok(()) => self.attachment_content(id),
                Err((status, text)) => json_response(status, text),
            }
            .with_header(http_header("X-Content-Type-Options", "nosniff"))
            .with_header(http_header(
                "Content-Security-Policy",
                "default-src 'none'; sandbox",
            ))
            .with_header(http_header("Cache-Control", "private, max-age=3600"))
            .with_header(http_header("Vary", "Cookie, Authorization"));
            let _ = request.respond(response);
            return;
        }
        if let Some(Socket::Screenshot) = lane {
            let id = parts[2];
            if let Err((status, text)) = self.authorize("GET", &route, token.as_deref()) {
                let _ = request.respond(json_response(status, text));
                return;
            }
            match self.screenshot(id) {
                Some(png) => {
                    let response = Response::from_data(png)
                        .with_header(
                            Header::from_bytes(&b"Content-Type"[..], &b"image/png"[..]).unwrap(),
                        )
                        .with_header(
                            Header::from_bytes(
                                &b"Cache-Control"[..],
                                &b"private, max-age=3600"[..],
                            )
                            .unwrap(),
                        );
                    let _ = request.respond(response);
                }
                None => {
                    let (status, text) = not_found(id);
                    let _ = request.respond(json_response(status, text));
                }
            }
            return;
        }
        // Panel polls have a limit. Every other request passes without one.
        let permit = if load::polled(&method, &request_parts) {
            let Some(permit) = self.polled_reads.enter() else {
                let text = json!({"error": "The controller is busy. Try again."}).to_string();
                let _ = request
                    .respond(json_response(503, text).with_header(http_header("Retry-After", "5")));
                return;
            };
            Some(permit)
        } else {
            None
        };
        // The delay after wrong passwords. It takes no password check place.
        let sign_in_from = (method == "POST" && request_parts == ["api", "auth", "login"])
            .then(|| request.remote_addr())
            .flatten()
            .map(|peer| peer.ip().to_canonical());
        if let Some(address) = sign_in_from {
            if !self.sign_in_delay.wait(address, self.sign_in_delay_unit) {
                let text = json!({"error": "Too many sign-in attempts. Try again."}).to_string();
                let _ = request
                    .respond(json_response(429, text).with_header(http_header("Retry-After", "4")));
                return;
            }
        }
        let stepup = request
            .headers()
            .iter()
            .find(|header| header.field.equiv("Cookie"))
            .and_then(|header| {
                header.value.as_str().split(';').find_map(|part| {
                    let (name, value) = part.trim().split_once('=')?;
                    (name == crate::root_access::STEPUP_COOKIE).then(|| value.to_string())
                })
            });
        let issued = std::cell::RefCell::new(None);
        let (status, text) = self.dispatch_call(
            &method,
            &path,
            &body,
            token.as_deref(),
            proof.as_deref(),
            Some(transport),
            stepup.as_deref(),
            &issued,
            guard::private_transport(&request, &self.trusted_proxies),
        );
        // The body of an approval can hold a password.
        if request_parts.len() == 3 && request_parts[1] == "root-requests" {
            zeroize::Zeroize::zeroize(&mut body);
        }
        // A slow client must not keep the place while it takes the answer.
        drop(permit);
        if let Some(address) = sign_in_from.filter(|_| status == 401) {
            self.sign_in_delay.failed(address);
        }
        if route.trim_matches('/') == "api/export/trajectories" {
            let dry_run = parse_json(&body)["dry_run"] == true;
            let response = Response::from_string(text)
                .with_status_code(StatusCode(status))
                .with_header(http_header("Cache-Control", "no-store"))
                .with_header(http_header("X-Content-Type-Options", "nosniff"))
                .with_header(http_header(
                    "Content-Type",
                    if status == 200 && !dry_run {
                        "application/x-ndjson"
                    } else {
                        "application/json"
                    },
                ));
            let _ = request.respond(response);
            return;
        }
        let mut response = json_response(status, text.clone());
        if route.trim_matches('/') == "api/permissions/pending"
            || matches!(
                request_parts.as_slice(),
                ["api", "sessions" | "cards", _, "transcript"]
                    | ["api", "sessions", _, "approvals", _, "review"]
            )
        {
            response = response
                .with_header(http_header("Cache-Control", "no-store"))
                .with_header(http_header("Vary", "Cookie, Authorization"))
                .with_header(http_header("Referrer-Policy", "no-referrer"));
        }
        // A draft read is scoped to one session and must never be served from a
        // cache: a stale draft would overwrite a newer one.
        if matches!(
            request_parts.as_slice(),
            ["api", "sessions", _, "draft", ..]
        ) {
            response = response.with_header(http_header("Cache-Control", "no-store"));
        }
        if matches!(route.trim_matches('/'), "api/updates" | "api/updates/check") {
            response = response.with_header(http_header("Cache-Control", "no-store"));
        }
        if route.trim_matches('/').starts_with("api/push/")
            || route == "/api/phone/git-credential"
            || route.trim_matches('/') == "api/providers/oauth/callback"
            || route.starts_with("/api/providers/oauth/")
            || route.trim_matches('/').starts_with("api/messaging")
            || matches!(
                request_parts.as_slice(),
                ["api", "projects", _, "forge", "connected", "credential"]
                    | [
                        "api",
                        "projects",
                        _,
                        "forge",
                        "connected",
                        "credential",
                        "remove"
                    ]
            )
        {
            response = response
                .with_header(http_header("Cache-Control", "no-store"))
                .with_header(http_header("Referrer-Policy", "no-referrer"));
        }
        if status == 503 && route.starts_with("/api/auth/") {
            response = response.with_header(http_header("Retry-After", "1"));
        }
        // A browser does not send a Secure cookie over plain HTTP.
        let secure = if guard::forwarded_https(&request) {
            "; Secure"
        } else {
            ""
        };
        // The panel keeps its session in an HttpOnly cookie; the token in the
        // JSON body stays for CLI clients. SameSite=Strict blocks cross-site
        // requests from carrying it.
        if status == 200 && (route == "/api/auth/login" || route == "/api/auth/setup") {
            if let Some(token) = parse_json(&text)["token"].as_str() {
                let cookie =
                    format!("entropy_session={token}; Path=/; HttpOnly; SameSite=Strict{secure}");
                if let Ok(header) = Header::from_bytes(&b"Set-Cookie"[..], cookie.as_bytes()) {
                    response = response.with_header(header);
                }
            }
        }
        // No Path, so that the browser sends it to the root routes only, also
        // behind a path prefix. No age, so that it ends with the browser.
        if let Some(value) = issued.into_inner() {
            let cookie = format!(
                "{}={value}; HttpOnly; SameSite=Strict{secure}",
                crate::root_access::STEPUP_COOKIE
            );
            if let Ok(header) = Header::from_bytes(&b"Set-Cookie"[..], cookie.as_bytes()) {
                response = response.with_header(header);
            }
        }
        if route == "/api/auth/logout" {
            let cookie =
                format!("entropy_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{secure}");
            if let Ok(header) = Header::from_bytes(&b"Set-Cookie"[..], cookie.as_bytes()) {
                response = response.with_header(header);
            }
        }
        // While sign-in is off the access probe hands a direct loopback
        // caller its proof, replacing any stale cookie from a previous
        // launch. HttpOnly keeps it out of page script and
        // SameSite=Strict keeps cross-site requests from carrying it.
        if route.trim_matches('/') == "api/fs/access"
            && status == 200
            && !self.auth_required()
            && transport.direct_loopback()
        {
            let cookie = format!(
                "entropy_interactive={}; Path=/; HttpOnly; SameSite=Strict",
                self.interactive_token
            );
            if let Ok(header) = Header::from_bytes(&b"Set-Cookie"[..], cookie.as_bytes()) {
                response = response.with_header(header);
            }
        }
        // Terminal polls, the probe and unredacted file text are per-call
        // state; never cache them.
        if route.trim_matches('/').starts_with("api/terminal/")
            || route.trim_matches('/') == "api/fs/access"
            || route.trim_matches('/') == "api/fs/edit"
        {
            response = response.with_header(http_header("Cache-Control", "no-store"));
        }
        let _ = request.respond(response);
    }

    fn attachment_content(&self, id: &str) -> Response<std::io::Cursor<Vec<u8>>> {
        let not_found_response = || {
            let (status, text) = not_found(id);
            json_response(status, text)
        };
        let record = match self.controller.attachments.get(id) {
            Ok(Some(record)) => record,
            Ok(None) => return not_found_response(),
            Err(err) => return json_response(500, json!({"error": err.to_string()}).to_string()),
        };
        let bytes = match std::fs::read(&record.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return not_found_response(),
            Err(_) => {
                return json_response(
                    500,
                    json!({"error": "attachment could not be read"}).to_string(),
                )
            }
        };
        let inline = crate::chat_attachments::is_inline_image(&record.mime);
        let mut response = Response::from_data(bytes).with_header(http_header(
            "Content-Type",
            if inline {
                &record.mime
            } else {
                "application/octet-stream"
            },
        ));
        if !inline {
            let filename: String = record
                .name
                .chars()
                .map(|c| match c {
                    ' '..='~' if !matches!(c, '"' | '\\' | '/' | '%') => c,
                    _ => '_',
                })
                .collect();
            response = response.with_header(http_header(
                "Content-Disposition",
                &format!("attachment; filename=\"{filename}\""),
            ));
        }
        response
    }
}

fn phone_endpoint_forbidden(method: &str, parts: &[&str]) -> bool {
    match parts {
        ["api", "projects", _, "forge", "source"]
        | ["api", "projects", _, "forge", "connected", "whoami" | "issues" | "pulls"]
            if method == "GET" =>
        {
            false
        }
        ["api", "projects", _, "forge", "connected", "credential"]
            if matches!(method, "GET" | "PUT") =>
        {
            false
        }
        ["api", "projects", _, "forge", "connected", "credential", "remove"]
            if method == "POST" =>
        {
            false
        }
        ["api", "acp", ..]
        | ["api", "projects", _, "acp", ..]
        | ["api", "hosts" | "lsp" | "workstations" | "runbooks" | "mcp" | "screenshots" | "forge", ..]
        | ["api", "projects", _, "environment" | "environments" | "runbooks" | "forge" | "location" | "repo-map", ..]
        | ["api", "cards", _, "environment" | "best-of", ..]
        | ["api", "chat", "editor", ..]
        | ["api", "fs", "enrollment"]
        | ["api", "cards", _, "publish", "retry" | "abandon"] => true,
        ["api", "plugins", id, ..] if method != "GET" => *id != crate::web_search::bundled::ID,
        ["api", "plugins"] => method != "GET",
        _ => false,
    }
}

fn http_header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid HTTP header")
}

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

fn apply_project_settings(
    instructions: &mut Vec<String>,
    settings: &mut crate::sandbox::ProjectSettings,
    formatters: &mut crate::formatters::Settings,
    mut payload: serde_json::Map<String, Value>,
    partial: bool,
) -> Result<(), crate::board::BoardError> {
    use crate::board::BoardError;
    if let Some(value) = payload.remove("instructions") {
        *instructions = serde_json::from_value(value)
            .map_err(|_| BoardError::Io("instructions must be an array of strings".into()))?;
    }
    if let Some(value) = payload.remove("formatters") {
        *formatters = formatters.updated(value, partial).map_err(BoardError::Io)?;
    }
    if let Some(value) = payload.get("verification_command") {
        if !value.is_null()
            && !value.as_str().is_some_and(|command| {
                !command.trim().is_empty() && command.len() <= 1024 && !command.contains('\0')
            })
        {
            return Err(BoardError::Io(
                "verification_command must be null or a nonempty command of at most 1024 bytes"
                    .into(),
            ));
        }
    }
    let worker = if partial {
        let Value::Object(mut current) = json!(settings) else {
            unreachable!("project settings serialize to an object");
        };
        for key in ["sandbox", "workstation", "transfers"] {
            if let (Some(Value::Object(fields)), Some(Value::Object(existing))) =
                (payload.get_mut(key), current.get_mut(key))
            {
                existing.append(fields);
                *fields = std::mem::take(existing);
            }
        }
        current.extend(payload);
        Value::Object(current)
    } else {
        // A replacement of the other project settings is not a request to
        // change the saved authorization for automatic triage.
        payload
            .entry("auto_triage")
            .or_insert_with(|| json!(settings.auto_triage));
        // The same holds for auto-dispatch and the run budget.
        payload
            .entry("unlimited_run_budget")
            .or_insert_with(|| json!(settings.unlimited_run_budget));
        payload
            .entry("auto_dispatch")
            .or_insert_with(|| json!(settings.auto_dispatch));
        // Naming stays opt-out: a replacement keeps the saved choice unless
        // the request explicitly changes it.
        payload
            .entry("session_naming_enabled")
            .or_insert_with(|| json!(settings.session_naming_enabled));
        payload
            .entry("max_turns")
            .or_insert_with(|| json!(settings.max_turns));
        payload
            .entry("max_minutes")
            .or_insert_with(|| json!(settings.max_minutes));
        payload
            .entry("max_cost_usd")
            .or_insert_with(|| json!(settings.max_cost_usd));
        Value::Object(payload)
    };
    let mut updated: crate::sandbox::ProjectSettings =
        serde_json::from_value(worker).map_err(|err| BoardError::Io(err.to_string()))?;
    updated.normalize_run_budget().map_err(BoardError::Io)?;
    // Workspace rules are validated where they are stored: every glob must
    // compile and every grant shape must be sound before a run depends on
    // it. Invalid rules are rejected instead of silently ignored.
    updated
        .sandbox
        .workspace_rules
        .validate()
        .map_err(BoardError::Io)?;
    // The WSL2 distro selection is validated the same way: an invalid name
    // is rejected at save instead of failing every worker run later.
    if let Some(wsl) = &updated.sandbox.wsl {
        wsl.validate().map_err(BoardError::Io)?;
    }
    if updated
        .repo_map_budget
        .is_some_and(|budget| budget > crate::repo_map::MAX_BUDGET)
    {
        return Err(BoardError::Io(
            "repo_map_budget must be null or between 0 and 8000 tokens".into(),
        ));
    }
    *settings = updated;
    Ok(())
}

/// Least role a request needs when sign-in is on. Reads are for viewers;
/// work (cards, chat, runs, approvals, queue) for operators; configuration
/// for admins; users and the sign-in switch for owners.
fn record_json(record: crate::plugin_api::PluginRecord) -> String {
    serde_json::to_string(&record.public()).unwrap_or_default()
}

fn checkpoint_force(body: &str) -> Result<bool, String> {
    #[derive(serde::Deserialize, Default)]
    struct Request {
        #[serde(default)]
        force: bool,
    }
    if body.trim().is_empty() {
        return Ok(false);
    }
    serde_json::from_str::<Request>(body)
        .map(|r| r.force)
        .map_err(|err| err.to_string())
}

fn json_response(status: u16, text: String) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(text)
        .with_status_code(StatusCode(status))
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
}

fn respond_sse(request: tiny_http::Request, run: impl FnOnce(&mut dyn FnMut(&str) -> bool)) {
    // The library chunk encoder buffers small frames. Flush each frame
    // directly so an idle provider does not hold the last event.
    let mut writer = request.into_writer();
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
        Cache-Control: no-cache\r\nX-Accel-Buffering: no\r\n\
        Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    if writer
        .write_all(head.as_bytes())
        .and_then(|_| writer.flush())
        .is_err()
    {
        return;
    }
    let mut open = true;
    run(&mut |frame| {
        if open && !frame.is_empty() {
            let chunk = format!("{:x}\r\n{frame}\r\n", frame.len());
            open = writer
                .write_all(chunk.as_bytes())
                .and_then(|_| writer.flush())
                .is_ok();
        }
        open
    });
    if open {
        let _ = writer.write_all(b"0\r\n\r\n");
        let _ = writer.flush();
    }
}

fn parse_compaction_method(value: &str) -> crate::compaction::Method {
    use crate::compaction::Method;
    match value {
        "remote" => Method::Remote,
        "snapcompact" => Method::Snapcompact,
        "handoff" => Method::Handoff,
        "shake" => Method::Shake,
        _ => Method::Soft,
    }
}

fn parse_memory_scope(value: Option<&str>) -> Option<crate::memory_graph::MemoryScope> {
    use crate::memory_graph::MemoryScope;
    let value = value?.trim();
    if value.is_empty() || value == "global" {
        return Some(MemoryScope::Global);
    }
    let (kind, id) = value.split_once(':')?;
    if id.trim().is_empty() {
        return None;
    }
    let id = id.to_string();
    match kind {
        "project" => Some(MemoryScope::Project { id }),
        "agent" => Some(MemoryScope::Agent { id }),
        "session" => Some(MemoryScope::Session { id }),
        _ => None,
    }
}

fn parse_memory_kind(value: Option<&str>) -> Option<crate::memory_graph::MemoryKind> {
    serde_json::from_value(serde_json::Value::String(value?.to_string())).ok()
}

fn parse_auth_source(
    value: &Value,
    secrets: Option<&crate::secret_store::SecretStore>,
) -> Result<crate::provider_config::AuthSource, String> {
    use crate::provider_config::AuthSource;
    match value["type"].as_str().unwrap_or("none") {
        "env" => {
            let var = value["var"].as_str().unwrap_or("").to_string();
            if var.is_empty() {
                Err("environment variable name is required".to_string())
            } else {
                Ok(AuthSource::Env { var })
            }
        }
        "file" => {
            let path = value["path"].as_str().unwrap_or("").to_string();
            if path.is_empty() {
                Err("credential file path is required".to_string())
            } else {
                Ok(AuthSource::File { path })
            }
        }
        "oauth" | "antigravity" => Err("use provider sign-in to connect an OAuth provider".into()),
        "inline" => {
            let store =
                secrets.ok_or_else(|| "inline credential store is unavailable".to_string())?;
            let value = value["value"].as_str().unwrap_or("");
            if value.is_empty() {
                return Err("inline credential value is required".to_string());
            }
            let secret = store.encrypt(value).map_err(|err| err.to_string())?;
            Ok(AuthSource::Inline { secret })
        }
        _ => Ok(AuthSource::None),
    }
}

fn provider_view(provider: &crate::provider_config::ProviderConfig) -> Value {
    let mut value = json!(provider);
    // The ciphertext stays on the controller. A client hands this marker back
    // to keep the stored key.
    if matches!(
        provider.auth,
        crate::provider_config::AuthSource::Inline { .. }
    ) {
        value["auth"] = json!({"type":"inline","secret":{"stored":true}});
    }
    if matches!(
        provider.auth,
        crate::provider_config::AuthSource::Antigravity { .. }
    ) {
        value["auth"] = json!({"type":"antigravity"});
    }
    value
}

fn oauth_result(result: Result<Value, crate::provider_oauth::Error>) -> (u16, String) {
    match result {
        Ok(value) => ok(value),
        Err(crate::provider_oauth::Error::Missing) => not_found("Provider sign-in was not found."),
        Err(error) => bad(&error.to_string()),
    }
}

fn parse_extension_scope(value: &str) -> crate::extension_catalog::ExtensionScope {
    use crate::extension_catalog::ExtensionScope;
    if value == "user" {
        ExtensionScope::User
    } else {
        ExtensionScope::Project(value.strip_prefix("project:").unwrap_or(value).to_string())
    }
}

fn parse_card_status(value: &str) -> crate::board::CardStatus {
    use crate::board::CardStatus;
    match value {
        "triage" => CardStatus::Triage,
        "todo" => CardStatus::Todo,
        "running" => CardStatus::Running,
        "plan_ready" => CardStatus::PlanReady,
        "paused" => CardStatus::Paused,
        "blocked" => CardStatus::Blocked,
        "review" => CardStatus::Review,
        "done" => CardStatus::Done,
        "canceled" => CardStatus::Canceled,
        "draft" => CardStatus::Draft,
        "archived" => CardStatus::Archived,
        _ => CardStatus::Ready,
    }
}

fn query_param(path: &str, key: &str) -> Option<String> {
    let query = path.split_once('?')?.1;
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.to_string())
}

/// A query parameter that carries human text: percent-decoded, `+` as space.
fn query_param_text(path: &str, key: &str) -> Option<String> {
    query_param(path, key).map(|value| percent_decode(&value))
}

fn pricing_keys(path: &str) -> Option<(String, String)> {
    let provider = query_param_text(path, "provider").filter(|v| !v.trim().is_empty())?;
    let model = query_param_text(path, "model").filter(|v| !v.trim().is_empty())?;
    Some((provider, model))
}

/// Percent-decode one query value; `+` is a space. Invalid escapes are kept
/// literally so a mangled needle still searches for what it says.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 2 < bytes.len() + 1 && index + 2 < bytes.len() + 1 => {
                let hex = bytes.get(index + 1..index + 3);
                match hex.and_then(|hex| {
                    std::str::from_utf8(hex)
                        .ok()
                        .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                }) {
                    Some(byte) => {
                        out.push(byte);
                        index += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

const REPO_STATUS_BYTES: u64 = 4 * 1024 * 1024;
const REPO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Branch and dirty state of a project checkout, read with
/// `git status -b --porcelain` (no shell, no hooks). `Err` when there is no
/// directory or Git cannot read it: the caller reports null, not a clean tree.
fn repo_state(directory: Option<&str>) -> Result<Value, String> {
    let directory = directory.ok_or_else(|| "no directory enrolled".to_string())?;
    let mut command = crate::execution::controller_git();
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "status",
            "-b",
            "--porcelain",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(directory);
    let out = crate::experiments::process::bounded_output(command, REPO_STATUS_BYTES, REPO_TIMEOUT)
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    if out.stdout.len() as u64 > REPO_STATUS_BYTES {
        return Err("The repository status is too large.".into());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let header = lines
        .next()
        .and_then(|line| line.strip_prefix("## "))
        .unwrap_or("");
    let name = header.split("...").next().unwrap_or("").trim();
    let branch = if let Some(rest) = name.strip_prefix("No commits yet on ") {
        Some(rest.to_string())
    } else if name.is_empty() || name.starts_with("HEAD") {
        None
    } else {
        Some(name.to_string())
    };
    let changed = lines.filter(|line| !line.trim().is_empty()).count();
    Ok(json!({"branch": branch, "dirty": changed > 0, "changed_files": changed}))
}

/// Summary rows for `GET /api/projects/summary`. Each count is read once per
/// project; a part that fails is null with its error in `errors`.
fn projects_summary(
    controller: &Controller,
    repo_reads: &load::SharedReads<Result<Value, String>>,
) -> Result<Vec<Value>, String> {
    use crate::interactions::{Filter, State};
    let projects = controller.board.projects().map_err(|e| e.to_string())?;
    // One read covers the newest card event of every project.
    let events = controller
        .board
        .latest_card_events()
        .map_err(|e| e.to_string());
    let mut rows = Vec::with_capacity(projects.len());
    // One grouped session read covers every project; a failed read stays
    // visible per row instead of falling back to a full listing.
    let activity = controller.sessions.project_activity();
    for project in projects {
        let mut errors = serde_json::Map::new();
        let cards = controller.board.cards(&project.id);
        let (by_status, running, card_activity) = match &cards {
            Ok(cards) => {
                let mut counts = serde_json::Map::new();
                for card in cards {
                    let key = serde_json::to_value(card.status)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default();
                    let n = counts.get(&key).and_then(Value::as_u64).unwrap_or(0);
                    counts.insert(key, json!(n + 1));
                }
                let running = cards
                    .iter()
                    .filter(|c| c.status == crate::board::CardStatus::Running)
                    .count();
                let latest = events
                    .as_ref()
                    .ok()
                    .and_then(|latest| latest.get(&project.id).copied());
                (Value::Object(counts), json!(running), latest)
            }
            Err(err) => {
                errors.insert("cards".into(), json!(err.to_string()));
                (Value::Null, Value::Null, None)
            }
        };
        if let Err(err) = &events {
            errors.insert("events".into(), json!(err));
        }
        let stalled = match controller.stalled_cards(&project.id, chrono::Duration::minutes(10)) {
            Ok(rows) => json!(rows.len()),
            Err(err) => {
                errors.insert("stalled".into(), json!(err));
                Value::Null
            }
        };
        let (sessions_active, session_activity) = match &activity {
            Ok(reads) => match reads.binary_search_by(|row| row.project.cmp(&project.id)) {
                Ok(i) => (json!(reads[i].active), reads[i].last_activity),
                Err(_) => (json!(0usize), None),
            },
            Err(err) => {
                errors.insert("sessions".into(), json!(format!("{err:?}")));
                (Value::Null, None)
            }
        };
        let interactions_pending = match controller.interactions.list(Filter {
            project: Some(&project.id),
            card: None,
            session: None,
            state: Some(State::Pending),
        }) {
            Ok(items) => json!(items.len()),
            Err(err) => {
                errors.insert("interactions".into(), json!(err));
                Value::Null
            }
        };
        let directory = project.directory.as_deref();
        let read = repo_reads.read(directory.unwrap_or_default(), || repo_state(directory));
        let repo = match read {
            Ok(repo) => repo,
            Err(err) => {
                if project.directory.is_some() {
                    errors.insert("repo".into(), json!(err));
                }
                Value::Null
            }
        };
        let sandbox = match controller.board.project_configuration(&project.id) {
            Ok((_, settings, _)) => json!({
                "mode": settings.sandbox.mode,
                "network": settings.sandbox.network,
                "offline": settings.offline,
                "local_only": settings.local_only,
            }),
            Err(err) => {
                errors.insert("settings".into(), json!(err.to_string()));
                Value::Null
            }
        };
        let last_activity_at = card_activity.into_iter().chain(session_activity).max();
        rows.push(json!({
            "id": project.id,
            "name": project.name,
            "directory": project.directory,
            "git_url": project.git_url,
            "created_at": project.created_at,
            "repo": repo,
            "cards": {"by_status": by_status},
            "running": running,
            "stalled": stalled,
            "sessions_active": sessions_active,
            "interactions_pending": interactions_pending,
            "last_activity_at": last_activity_at,
            "sandbox": sandbox,
            "errors": errors,
        }));
    }
    Ok(rows)
}

fn ok(value: Value) -> (u16, String) {
    (200, value.to_string())
}

fn bad(message: &str) -> (u16, String) {
    (400, json!({"error": message}).to_string())
}

fn conflict(message: &str) -> (u16, String) {
    (409, json!({"error": message}).to_string())
}

fn password_checks_busy() -> (u16, String) {
    let text = "The controller is busy with other password checks. Try again.";
    (503, json!({ "error": text }).to_string())
}

/// The largest body of a route that declares no limit of its own.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_ANONYMOUS_BODY_BYTES: usize = 256 * 1024;

fn body_too_large() -> (u16, String) {
    (
        413,
        json!({"error": "The request body is too large."}).to_string(),
    )
}

fn not_found(message: &str) -> (u16, String) {
    (404, json!({"error": message}).to_string())
}

fn orchestrator_response(definition: crate::agents::AgentDefinition) -> Value {
    let is_default = definition == crate::agents::AgentRegistry::built_in_orchestrator();
    let mut response = json!(definition);
    response["is_default"] = json!(is_default);
    response
}

/// Status shown in the board is derived only from persisted check rows. A
/// missing check stays `not_run`, never `passed`.
pub fn check_display(outcome: Option<CheckOutcome>) -> &'static str {
    match outcome {
        Some(CheckOutcome::Passed) => "passed",
        Some(CheckOutcome::Failed) => "failed",
        Some(CheckOutcome::NotRun) | None => "not_run",
    }
}

/// Helper used by tests that need a Response body without a socket.
pub fn body_bytes(text: &str) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    use std::io::Write;
    let _ = cursor.write_all(text.as_bytes());
    cursor.into_inner()
}

/// Method names accepted by the API, for client code generation.
pub const METHODS: &[&str] = &["GET", "POST"];

/// Keep tiny_http's Method type referenced so API users can build requests.
pub fn method_from(name: &str) -> Method {
    match name {
        "POST" => Method::Post,
        _ => Method::Get,
    }
}

#[cfg(test)]
mod approval_preview_tests {
    use super::*;

    fn preview(tool: &str) -> Value {
        let mut definition = json!({
            "system_prompt":"Old prompt","soul_md":"","model":"","planner_model":null,"editor_model":null
        });
        let before = definition.clone();
        definition["system_prompt"] = json!("New prompt");
        json!({
            "kind":tool,"scope":"project","project_id":"p","name":"reviewer",
            "before_revision":"a".repeat(64),"before":before,
            "after":if tool == "agent_edit" { definition } else { Value::Null }
        })
    }

    #[test]
    fn exact_expiry_records_one_decision_and_preserves_an_operator_win() {
        use crate::tool_permissions::ApprovalScope;
        let dir = Controller::scratch("approval-expiry-events");
        let c = Controller::open_event_memory_fixture(&dir, 1).unwrap();
        let project = c.board.create_project("Approval events").unwrap();
        let session = c.sessions.create("reviewer", &project.id, "Test").unwrap();
        let proposal = preview("agent_edit");
        let hash = crate::types::revision_of(proposal.to_string().as_bytes());
        for (caller, state) in [("timer", "expired"), ("operator", "approved")] {
            let request = c
                .permissions
                .request_with_proposal(
                    "reviewer",
                    "agent_edit",
                    &hash,
                    &ApprovalScope {
                        project: Some(&project.id),
                        session: Some(&session.id),
                        profile: Some("general"),
                        card: None,
                        caller,
                    },
                    &[],
                    &proposal,
                )
                .unwrap();
            if state == "approved" {
                c.permissions.approve(&request.id).unwrap();
            }
            assert_eq!(
                c.permissions.expire_pending(&request.id).unwrap(),
                state == "expired"
            );
            assert!(!c.permissions.expire_pending(&request.id).unwrap());
            let events = c
                .event_log
                .view(&project.id, "general")
                .recent(i64::MAX, 100)
                .unwrap();
            let matching: Vec<_> = events["hits"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["body"]["id"] == request.id)
                .collect();
            assert_eq!(matching.len(), 2, "{events}");
            assert_eq!(matching[1]["kind"], "approval.request");
            assert_eq!(matching[0]["kind"], "approval.decision");
            assert_eq!(matching[0]["session"], session.id);
            assert_eq!(
                matching[0]["body"],
                json!({"id":request.id,"tool":"agent_edit","state":state})
            );
        }
    }

    fn api() -> Api {
        let state = Controller::scratch("approval-preview-api");
        let mut api = Api::new(Arc::new(Controller::open_fixture(&state, 1).unwrap()));
        api.require_auth = false;
        api
    }

    #[test]
    fn generic_request_cannot_mint_agent_change_approvals() {
        let api = api();
        for tool in ["agent_edit", "agent_delete"] {
            let body = json!({"tool": tool, "arguments_hash": "forged", "proposal": {}});
            assert_eq!(
                api.handle("POST", "/api/permissions/chat/request", &body.to_string())
                    .0,
                400
            );
        }
        assert!(api.controller.permissions.pending(None).unwrap().is_empty());
    }

    #[test]
    fn a_child_transcript_resolves_the_request_in_its_parent_approval_scope() {
        let api = api();
        let c = &api.controller;
        let project = c.board.create_project("Test").unwrap();
        let parent = c
            .sessions
            .create("orchestrator", &project.id, "Parent")
            .unwrap();
        let child = c.sessions.create("reviewer", &project.id, "Child").unwrap();
        let context = crate::run_context::RunContext::chat(
            crate::run_context::RunIdentity::new(
                c.platform,
                &project.id,
                "orchestrator",
                Some(&parent.id),
                "test",
            ),
            Some(&c.permissions),
            false,
            &[],
            &[],
        );
        let child_context = context.child("reviewer", &child.id, &parent.id, &[], &c.permissions);
        let preview = preview("agent_edit");
        let hash = crate::types::revision_of(preview.to_string().as_bytes());
        let request = c
            .permissions
            .request_with_proposal(
                "reviewer",
                "agent_edit",
                &hash,
                &child_context.approval_scope(),
                &[],
                &preview,
            )
            .unwrap();
        assert_eq!(request.session.as_deref(), Some(parent.id.as_str()));
        let mut tracker = crate::approval_transcript::ToolApproval::default();
        let (event, pending) = tracker
            .pending(
                "child",
                &json!({"name":"reviewer","scope":"project"}),
                &request,
                Some((&c.sessions, child.id.as_str())),
            )
            .wire();
        assert_eq!(event, "approval");
        assert_eq!(pending["transcript_session"], child.id);
        assert!(pending.get("approval_session").is_none() && pending.get("proposal").is_none());
        c.permissions.approve(&request.id).unwrap();
        let (event, resolved) = tracker.resolved(Some(&c.permissions)).unwrap().wire();
        assert_eq!(event, "approval_resolved");
        assert_eq!(resolved["state"], "approved");
        assert_eq!(resolved["transcript_session"], child.id);
        assert!(resolved.get("approval_session").is_none() && resolved.get("proposal").is_none());
        let path = format!("/api/sessions/{}/transcript", child.id);
        let (status, entries) = api.handle("GET", &path, "");
        assert_eq!(status, 200, "{entries}");
        let rows: Value = serde_json::from_str(&entries).unwrap();
        let approval: Value = serde_json::from_str(rows[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(approval["state"], "approved");
        assert!(approval.get("approval_session").is_none() && approval.get("review").is_none());
        let owner = c
            .auth
            .setup_owner("owner", "fixture-password")
            .unwrap()
            .unwrap();
        let path = format!("/api/sessions/{}/approvals/{}/review", child.id, request.id);
        assert_eq!(
            api.handle_with_auth("GET", &path, "", Some(&owner.token)).0,
            200
        );

        let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let root = format!("http://{}", socket.server_addr());
        let paths = [
            path,
            format!("/api/sessions/{}/transcript", child.id),
            "/api/cards/unused/transcript".into(),
            "/api/permissions/pending".into(),
        ];
        std::thread::scope(|scope| {
            scope.spawn(move || {
                for _ in 0..4 {
                    api.respond(
                        socket
                            .recv_timeout(std::time::Duration::from_secs(60))
                            .unwrap()
                            .unwrap(),
                    );
                }
            });
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .build()
                .unwrap();
            for path in paths {
                let response = client
                    .get(format!("{root}{path}"))
                    .header("Cookie", format!("entropy_session={}", owner.token))
                    .send()
                    .unwrap();
                assert_eq!(response.headers()["cache-control"], "no-store", "{path}");
                assert!(
                    response.headers()["vary"]
                        .to_str()
                        .unwrap()
                        .contains("Cookie"),
                    "{path}"
                );
            }
        });
    }

    #[test]
    fn password_checks_have_a_limit() {
        let api = api();
        let held: Vec<_> = std::iter::from_fn(|| api.password_checks.enter()).collect();
        assert_eq!(held.len(), 4);
        let body = json!({"name":"a","password":"fixture-password",
            "link":"1.a","role":"viewer"})
        .to_string();
        for path in ["login", "setup", "redeem", "password"] {
            let (status, text) = api.handle("POST", &format!("/api/auth/{path}"), &body);
            assert_eq!(status, 503, "{path}: {text}");
        }
    }

    #[test]
    fn operator_can_review_exact_agent_change_once_or_deny_without_a_hash() {
        use crate::auth::Role;
        use crate::tool_permissions::{ApprovalScope, Remember};

        let api = api();
        let sign_in = |name, role| {
            api.controller
                .auth
                .set_password(name, role, "fixture-password")
                .unwrap();
            api.controller
                .auth
                .authenticate(name, "fixture-password")
                .unwrap()
                .unwrap()
                .token
        };
        let viewer = sign_in("viewer", Role::Viewer);
        let operator = sign_in("operator", Role::Operator);
        let permissions = &api.controller.permissions;
        let scope = ApprovalScope {
            project: Some("p"),
            session: Some("s"),
            profile: None,
            card: None,
            caller: "chat",
        };
        let proposal = preview("agent_edit");
        let hash = &crate::types::revision_of(proposal.to_string().as_bytes());
        let edit = permissions
            .request_with_proposal("chat", "agent_edit", hash, &scope, &[], &proposal)
            .unwrap();
        let pending = "/api/permissions/pending";
        for token in [None, Some(viewer.as_str()), Some("invalid-token")] {
            assert_eq!(
                api.handle_with_auth("GET", pending, "", token),
                (200, "[]".into())
            );
        }
        let query = format!("{pending}?agent=chat");
        let response = api.handle_with_auth("GET", &query, "", Some(&operator));
        assert_eq!(response.0, 200);
        let rows: Value = serde_json::from_str(&response.1).unwrap();
        assert_eq!(rows[0]["id"], edit.id);
        assert_eq!(rows[0]["proposal"], proposal);
        assert_eq!(rows[0]["arguments_hash"], hash.as_str());
        assert_eq!(rows[0]["remember_options"], json!(["once"]));

        let approve = format!("/api/permissions/approvals/{}/approve", edit.id);
        let valid = json!({"reviewed_hash":hash}).to_string();
        assert_eq!(api.handle("POST", &approve, &valid).0, 401);
        assert_eq!(
            api.handle_with_auth("POST", &approve, &valid, Some(&viewer))
                .0,
            403
        );
        for invalid in [
            json!({}),
            json!({"reviewed_hash":"other"}),
            json!({"reviewed_hash":hash,"remember":"project"}),
        ] {
            assert_eq!(
                api.handle_with_auth("POST", &approve, &invalid.to_string(), Some(&operator))
                    .0,
                400
            );
        }
        // A bridge action with a known ID must not bypass signed-in review.
        for approve in [true, false] {
            assert!(permissions
                .resolve_external(&edit.id, approve, Remember::Once, None, Some(hash))
                .is_err());
        }
        let response = api.handle_with_auth("POST", &approve, &valid, Some(&operator));
        assert_eq!(response.0, 200);
        assert!(serde_json::from_str::<Value>(&response.1)
            .unwrap()
            .get("proposal")
            .is_none());
        assert_eq!(
            api.handle_with_auth("POST", &approve, &valid, Some(&operator))
                .0,
            400
        );

        let deletion = preview("agent_delete");
        let delete_hash = &crate::types::revision_of(deletion.to_string().as_bytes());
        let delete = permissions
            .request_with_proposal("chat", "agent_delete", delete_hash, &scope, &[], &deletion)
            .unwrap();
        let deny = format!("/api/permissions/approvals/{}/deny", delete.id);
        assert_eq!(api.handle("POST", &deny, "").0, 401);
        let response = api.handle_with_auth("POST", &deny, "", Some(&operator));
        assert_eq!(response.0, 200);
        assert!(serde_json::from_str::<Value>(&response.1)
            .unwrap()
            .get("proposal")
            .is_none());
        assert!(permissions.pending(None).unwrap().is_empty());
    }

    #[test]
    fn reopening_store_revokes_pending_and_unconsumed_approved_previews() {
        use crate::tool_permissions::{ApprovalDecision, ApprovalScope, PermissionStore, Remember};
        use std::time::Instant;

        let state = Controller::scratch("approval-preview-restart");
        std::fs::create_dir_all(&state).unwrap();
        let path = state.join("permissions.db");
        let store = PermissionStore::open(&path).unwrap();
        let scope = ApprovalScope {
            project: Some("p"),
            session: Some("s"),
            profile: None,
            card: None,
            caller: "chat",
        };
        let edit = preview("agent_edit");
        let edit_hash = &crate::types::revision_of(edit.to_string().as_bytes());
        let pending = store
            .request_with_proposal("chat", "agent_edit", edit_hash, &scope, &[], &edit)
            .unwrap();
        let deletion = preview("agent_delete");
        let delete_hash = &crate::types::revision_of(deletion.to_string().as_bytes());
        let approved = store
            .request_with_proposal("chat", "agent_delete", delete_hash, &scope, &[], &deletion)
            .unwrap();
        store
            .resolve_external(
                &approved.id,
                true,
                Remember::Once,
                Some(crate::auth::Role::Operator),
                Some(delete_hash),
            )
            .unwrap();
        let legacy = store.request("chat", "read", "legacy-hash").unwrap();
        drop(store);

        let store = PermissionStore::open(&path).unwrap();
        assert_eq!(store.pending(None).unwrap(), vec![legacy]);
        for id in [pending.id, approved.id] {
            assert!(matches!(
                store.take_decision(&id, Instant::now(), || false).unwrap(),
                Some(ApprovalDecision::Denied)
            ));
        }
    }
}
