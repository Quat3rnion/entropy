//! Controller HTTP API. The web board and the CLI use the same operations;
//! the handler is a plain function so parity can be tested without a socket.

use crate::chat_attachments::ChatAttachment;
use crate::controller::{ChatSelection, Controller};
use crate::dispatch::Decision;
use crate::verifier::CheckOutcome;
use serde_json::{json, Value};
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;
use tiny_http::{Header, Method, Response, StatusCode};

mod connected_forge;
mod event_memory;
mod hosts;
mod messaging_gateway;
mod openapi;
mod panel;
mod profiles;
mod recipes;
mod routes;
mod skills_hub;
pub(crate) mod tool_catalogue;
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

pub struct Api {
    pub controller: Arc<Controller>,
    require_auth: bool,
    panel: Option<panel::Panel>,
    local_origin: Option<std::net::SocketAddr>,
    phone_token: Option<String>,
    editor_requests: crate::editor_chat::Requests,
    provider_sign_ins: Arc<crate::provider_oauth::Attempts>,
    #[cfg(test)]
    connected_forge_fixture:
        Option<Result<crate::forge_instances::ForgeInstances, crate::forge_instances::ConfigError>>,
}

impl Api {
    pub fn new(controller: Arc<Controller>) -> Self {
        controller
            .dispatch_owner
            .get_or_init(|| Arc::downgrade(&controller));
        let require_auth = std::env::var("ENTROPY_REQUIRE_AUTH")
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        Self {
            controller,
            require_auth,
            panel: None,
            local_origin: None,
            phone_token: None,
            editor_requests: Default::default(),
            provider_sign_ins: Default::default(),
            #[cfg(test)]
            connected_forge_fixture: None,
        }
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

    fn dispatch_json(&self, operation: Inner, call: &routes::Call<'_>) -> (u16, String) {
        use Inner::*;
        let routes::Call {
            method,
            parts,
            path,
            body,
            token,
        } = *call;
        match operation {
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
            GetProjectsProjectRunbooks => {
                let project = &parts[2];
                crate::recipes::runbook_catalog(&self.controller, project)
                    .map_or_else(|err| bad(&err), ok)
            }
            GetCardsCardRecipe => {
                let card = &parts[2];
                let card = match self.controller.board.card(card) {
                    Ok(card) if card.recipe.is_some() => card,
                    _ => return not_found("This card is not a recipe run."),
                };
                crate::recipes::progress(&self.controller, &card).map_or_else(|err| bad(&err), ok)
            }
            GetHealth => {
                let mut health = json!({
                    "status": "ok",
                    "sandbox_warmup": self.controller.sandbox_warmup_status(),
                    "storage": self.controller.storage_health,
                    "event_log": self.controller.event_log.health(),
                });
                if self.controller.on_phone() {
                    health["platform"] = json!("android_local");
                }
                ok(health)
            }
            GetUpdates | PostUpdatesCheck => {
                let manual = matches!(operation, PostUpdatesCheck);
                ok(json!(self.controller.releases.check(manual)))
            }
            GetOpenapiJson => (200, include_str!("server/openapi.json").into()),
            PostExportTrajectories => match serde_json::from_str(body) {
                Ok(filters) => match trajectories::export(&self.controller, filters) {
                    Ok(payload) => (200, payload),
                    Err(trajectories::Error::Filter(error)) => bad(error),
                    Err(trajectories::Error::Storage) => (
                        500,
                        json!({"error":"Could not read export data safely."}).to_string(),
                    ),
                },
                Err(_) => bad("Invalid trajectory export filters."),
            },
            GetCheckpointsStats => match self.controller.checkpoints.stats() {
                Ok(stats) => ok(json!(stats)),
                Err(err) => bad(&err),
            },
            GetCheckpoints => {
                let session = query_param(path, "session");
                let card = query_param(path, "card");
                match self
                    .controller
                    .checkpoints
                    .list(session.as_deref(), card.as_deref())
                {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err),
                }
            }
            GetCheckpointsIdDiff => {
                let verb = method;
                let id = &parts[2];
                let checkpoint = match self.controller.checkpoints.get(id) {
                    Ok(Some(checkpoint)) => checkpoint,
                    Ok(None) => {
                        return (404, json!({"error": "Checkpoint not found."}).to_string())
                    }
                    Err(err) => return bad(&err),
                };
                let force = if verb == "POST" {
                    match checkpoint_force(body) {
                        Ok(force) => Some(force),
                        Err(err) => return bad(&err),
                    }
                } else {
                    None
                };
                match self.controller.checkpoint_action(&checkpoint, force) {
                    Ok(value) => ok(value),
                    Err(err) => bad(&err),
                }
            }
            PostSessionsIdUndo => {
                let id = &parts[2];
                let action = &parts[3];
                let force = match checkpoint_force(body) {
                    Ok(force) => force,
                    Err(err) => return bad(&err),
                };
                match self.controller.rewind_session(id, *action == "redo", force) {
                    Ok(report) => ok(json!(report)),
                    Err(err) => bad(&err),
                }
            }
            GetSandbox => ok(json!(crate::sandbox::runtime_for(self.controller.platform))),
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
            PostProjects => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(_) => return bad("invalid JSON"),
                };
                let name = payload["name"].as_str().unwrap_or("");
                if self.controller.on_phone() {
                    return self
                        .controller
                        .create_phone_project(name, None)
                        .map_or_else(|err| bad(&err), |project| (201, json!(project).to_string()));
                }
                match self.controller.board.create_project(name) {
                    Ok(project) => (201, serde_json::to_string(&project).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            // One row per project for the Projects page. The browser does not read
            // cards, sessions and interactions per project. Unknown counts are null.
            GetProjectsSummary => match projects_summary(&self.controller) {
                Ok(rows) => ok(json!(rows)),
                Err(err) => bad(&err),
            },
            GetCardsCardEnvironment => {
                let card = &parts[2];
                let card = match self.controller.board.card(card) {
                    Ok(card) => card,
                    Err(err) => return not_found(&err.to_string()),
                };
                self.environment_selection(method, &card.project_id, &card.id, body)
            }
            GetProjectsProjectGoals => {
                let project = &parts[2];
                match crate::goals::project_view(&self.controller, project) {
                    Ok(rows) => ok(rows),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectGoals => {
                let project = &parts[2];
                let input = match serde_json::from_str(body) {
                    Ok(input) => input,
                    Err(err) => return bad(&err.to_string()),
                };
                match crate::goals::create(&self.controller, project, input) {
                    Ok(goal) => (201, goal.to_string()),
                    Err(err) => bad(&err),
                }
            }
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
            GetProjectsProjectRepoMap => {
                let project_id = &parts[2];
                let board = &self.controller.board;
                let project = match board.project(project_id) {
                    Ok(project) => project,
                    Err(crate::board::BoardError::NotFound(_)) => {
                        return not_found("project not found")
                    }
                    Err(error) => return bad(&error.to_string()),
                };
                let Some(directory) = project.directory else {
                    return ok(
                        json!({"status":"unavailable", "reason":"This project has no enrolled checkout."}),
                    );
                };
                let settings = match board.project_settings(project_id) {
                    Ok(settings) => settings,
                    Err(error) => return bad(&error.to_string()),
                };
                let budget = crate::repo_map::budget(settings.repo_map_budget, None);
                let sandbox = crate::sandbox::Sandbox {
                    settings,
                    state_dir: Some(self.controller.dir.clone()),
                    read_only: true,
                    environment: None,
                    ..Default::default()
                };
                let view = crate::repo_map::get(
                    std::path::Path::new(&directory),
                    sandbox,
                    crate::repo_map::Focus::default(),
                    budget,
                    crate::repo_map::QUERY_WAIT,
                );
                ok(json!(view))
            }
            GetProjects => match self.controller.board.projects() {
                Ok(projects) => ok(json!(projects)),
                Err(err) => bad(&err.to_string()),
            },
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
                match self.controller.auth.set_password(
                    payload["name"].as_str().unwrap_or(""),
                    role,
                    payload["password"].as_str().unwrap_or(""),
                ) {
                    Ok(principal) => ok(json!(principal)),
                    Err(err) if err == crate::auth::LAST_OWNER_DEMOTION => {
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
            PostCompaction => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let messages: Vec<crate::compaction::CompactMessage> =
                    match serde_json::from_value(payload["messages"].clone()) {
                        Ok(messages) => messages,
                        Err(err) => return bad(&err.to_string()),
                    };
                let method = parse_compaction_method(payload["method"].as_str().unwrap_or("soft"));
                let result =
                    crate::compaction::compact(&messages, method, payload["focus"].as_str());
                ok(json!(result))
            }
            PostCompactionShake => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let messages: Vec<crate::compaction::CompactMessage> =
                    match serde_json::from_value(payload["messages"].clone()) {
                        Ok(messages) => messages,
                        Err(err) => return bad(&err.to_string()),
                    };
                let target = match payload["target"].as_str().unwrap_or("elide") {
                    "images" => crate::compaction::ShakeTarget::Images,
                    "thinking" => crate::compaction::ShakeTarget::Thinking,
                    _ => crate::compaction::ShakeTarget::Elide,
                };
                ok(json!(crate::compaction::shake(&messages, target)))
            }
            GetBoards => match self.controller.boards.list() {
                Ok(boards) => ok(json!(boards)),
                Err(err) => bad(&err),
            },
            PostBoards => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.boards.create(
                    payload["slug"].as_str().unwrap_or(""),
                    payload["name"].as_str().unwrap_or(""),
                ) {
                    Ok(board) => (201, serde_json::to_string(&board).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            GetBoardsCurrent => match self.controller.boards.current() {
                Ok(board) => ok(json!(board)),
                Err(err) => bad(&err),
            },
            PostBoardsSlugCurrent => {
                let slug = &parts[2];
                match self.controller.boards.set_current(slug) {
                    Ok(()) => ok(json!({"slug": slug, "current": true})),
                    Err(err) => bad(&err),
                }
            }
            PostBoardsSlugTenant => {
                let slug = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self
                    .controller
                    .boards
                    .set_tenant(slug, payload["tenant"].as_str())
                {
                    Ok(board) => ok(json!(board)),
                    Err(err) => bad(&err),
                }
            }
            GetSchedules => {
                let project = query_param(path, "project");
                match self.controller.schedules.list(project.as_deref()) {
                    Ok(mut schedules) => {
                        schedules.retain(|s| {
                            !matches!(
                                s.target,
                                crate::scheduler::ScheduleTarget::Goal { .. }
                                    | crate::scheduler::ScheduleTarget::Recipe { .. }
                                    | crate::scheduler::ScheduleTarget::HostProbe { .. }
                            )
                        });
                        ok(json!(schedules))
                    }
                    Err(err) => bad(&err),
                }
            }
            PostSchedules => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                if payload["target"]["type"] == "goal" {
                    return bad("Manage heartbeat schedules in Goals.");
                }
                if payload["target"]["type"] == "recipe" {
                    return bad("Manage recipe schedules in Recipes.");
                }
                if payload["target"]["type"] == "host_probe" {
                    return bad("Manage host probe schedules in Hosts.");
                }
                let kind = if payload["kind"]["type"].as_str() == Some("daily") {
                    crate::scheduler::ScheduleKind::Daily {
                        time: payload["kind"]["time"].as_str().unwrap_or("").to_string(),
                    }
                } else {
                    crate::scheduler::ScheduleKind::Interval {
                        seconds: payload["kind"]["seconds"].as_u64().unwrap_or(3600),
                    }
                };
                let from = chrono::Utc::now();
                let project_id = payload["project_id"].as_str().unwrap_or("");
                let created = self.controller.agents.with_definition_bindings(|| {
                    use crate::scheduler::ScheduleTarget;
                    let requested = payload["profile_id"].as_str();
                    let (target, profile) = if payload["target"]["type"].as_str() == Some("prompt")
                    {
                        (
                            ScheduleTarget::Prompt {
                                text: payload["target"]["text"].as_str().unwrap_or("").into(),
                            },
                            self.controller.active_profile(
                                project_id,
                                requested.unwrap_or(crate::profiles::GENERAL),
                            )?,
                        )
                    } else {
                        let id = payload["target"]["id"]
                            .as_str()
                            .or_else(|| payload["card_id"].as_str())
                            .unwrap_or("");
                        let card = self.controller.board.card(id).map_err(|e| e.to_string())?;
                        if card.project_id != project_id
                            || requested.is_some_and(|p| p != card.owner_profile)
                        {
                            return Err("Choose a card owned by the schedule profile.".into());
                        }
                        (
                            ScheduleTarget::Card { id: id.into() },
                            self.controller
                                .active_profile(project_id, &card.owner_profile)?,
                        )
                    };
                    self.controller.schedules.create_for_profile(
                        &target,
                        project_id,
                        kind,
                        from,
                        &profile.id,
                    )
                });
                match created {
                    Ok(schedule) => (201, serde_json::to_string(&schedule).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            PostSchedulesRunDue => match self.controller.run_due_schedules() {
                Ok(runs) => ok(json!(runs)),
                Err(err) => bad(&err),
            },
            // Latest measured context occupancy for the project chat and cards.
            // An unmeasured card has no entry.
            GetProjectsProjectContext => {
                let project_id = &parts[2];
                let cards = match self.controller.board.cards(project_id) {
                    Ok(cards) => cards,
                    Err(err) => return bad(&err.to_string()),
                };
                let ids: Vec<String> = cards.into_iter().map(|card| card.id).collect();
                let usage = &self.controller.usage;
                match (
                    usage.context("chat", project_id),
                    usage.contexts("card", &ids),
                ) {
                    (Ok(chat), Ok(snapshots)) => {
                        let cards: serde_json::Map<String, Value> = snapshots
                            .into_iter()
                            .map(|snapshot| (snapshot.scope_id.clone(), json!(snapshot)))
                            .collect();
                        ok(json!({"chat": chat, "cards": cards}))
                    }
                    (Err(err), _) | (_, Err(err)) => bad(&err),
                }
            }
            // Latest run transcript: {session, entries, runs}, or null when the
            // card never ran with a recorded session.
            GetCardsCardTranscript => {
                let card_id = &parts[2];
                let sessions = &self.controller.sessions;
                let runs = match sessions.card_sessions(card_id) {
                    Ok(runs) => runs,
                    Err(err) => return bad(&err.to_string()),
                };
                let chosen = query_param(path, "session")
                    .filter(|id| runs.contains(id))
                    .or_else(|| runs.first().cloned());
                match chosen {
                    None => ok(Value::Null),
                    Some(id) => match (sessions.get(&id), sessions.transcript(&id)) {
                        (Ok(session), Ok(mut entries)) => {
                            self.transcript_approval_states(&id, &mut entries);
                            ok(json!({"session": session, "entries": entries, "runs": runs}))
                        }
                        (Err(err), _) | (_, Err(err)) => bad(&err.to_string()),
                    },
                }
            }
            // One scope: ?card=ID, ?session=ID or ?project=ID (project chat).
            GetContext => {
                let scope = [
                    ("card", "card"),
                    ("session", "session"),
                    ("project", "chat"),
                ]
                .into_iter()
                .find_map(|(param, scope)| query_param(path, param).map(|id| (scope, id)));
                match scope {
                    Some((scope, id)) => match self.controller.usage.context(scope, &id) {
                        Ok(snapshot) => ok(json!(snapshot)),
                        Err(err) => bad(&err),
                    },
                    None => bad("give card, session or project"),
                }
            }
            GetProjectsProjectStalled => {
                let project_id = &parts[2];
                let minutes = query_param(path, "minutes")
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(10)
                    .clamp(0, 24 * 60);
                match self
                    .controller
                    .stalled_cards(project_id, chrono::Duration::minutes(minutes))
                {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardRelease => {
                let card_id = &parts[2];
                match self.controller.release_card(card_id) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardAutoRun => {
                let card_id = &parts[2];
                // Bounded automatic run: the controller reserves, runs the
                // agent loop, verifies and lands the card; the circuit
                // breaker blocks it after repeated failures.
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let max_attempts = payload["max_attempts"].as_u64().unwrap_or(3).min(10) as u32;
                match self.controller.auto_run_card(card_id, max_attempts) {
                    Ok(outcome) => ok(serde_json::to_value(outcome).unwrap_or(json!({}))),
                    Err(err) => bad(&err),
                }
            }
            PatchCardsCardPlan => {
                let card = &parts[2];
                self.change_card_plan(card, "edit", body)
            }
            PostCardsCardPlanApprove => {
                let card = &parts[2];
                let action = &parts[4];
                self.change_card_plan(card, action, body)
            }
            PostCardsCardSchedule => {
                let card_id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let kind = if payload["kind"]["type"].as_str() == Some("daily") {
                    crate::scheduler::ScheduleKind::Daily {
                        time: payload["kind"]["time"].as_str().unwrap_or("").to_string(),
                    }
                } else {
                    crate::scheduler::ScheduleKind::Interval {
                        seconds: payload["kind"]["seconds"].as_u64().unwrap_or(86400),
                    }
                };
                let created = self.controller.agents.with_definition_bindings(|| {
                    let card = self
                        .controller
                        .board
                        .card(card_id)
                        .map_err(|err| err.to_string())?;
                    if payload["project_id"]
                        .as_str()
                        .is_some_and(|id| id != card.project_id)
                    {
                        return Err("The scheduled card belongs to another project.".into());
                    }
                    self.controller
                        .active_profile(&card.project_id, &card.owner_profile)?;
                    self.controller.schedules.create_for_profile(
                        &crate::scheduler::ScheduleTarget::Card {
                            id: (*card_id).into(),
                        },
                        &card.project_id,
                        kind,
                        chrono::Utc::now(),
                        &card.owner_profile,
                    )
                });
                match created {
                    Ok(schedule) => (201, serde_json::to_string(&schedule).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            PostSchedulesIdRun => {
                let id = &parts[2];
                match self.controller.run_schedule(id) {
                    Ok(run) => ok(json!(run)),
                    Err(err) => bad(&err),
                }
            }
            PostSchedulesIdEnable => {
                let id = &parts[2];
                if let Err(err) = self.standalone_schedule(id) {
                    return bad(&err);
                }
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self
                    .controller
                    .schedules
                    .set_enabled(id, payload["enabled"].as_bool().unwrap_or(true))
                {
                    Ok(schedule) => ok(json!(schedule)),
                    Err(err) => bad(&err),
                }
            }
            DeleteSchedulesId => {
                let id = &parts[2];
                if let Err(err) = self.standalone_schedule(id) {
                    return bad(&err);
                }
                match self.controller.schedules.delete(id) {
                    Ok(()) => {
                        if let Err(err) = self.controller.queue.remove_target("schedule", id) {
                            return bad(&err);
                        }
                        ok(json!({"id": id, "deleted": true}))
                    }
                    Err(err) => bad(&err),
                }
            }
            PostOtlpExport => {
                let Some(exporter) = &self.controller.otlp else {
                    return bad("OTLP export is not configured");
                };
                let spans: Vec<crate::otlp::GenAiSpan> = match serde_json::from_str(body) {
                    Ok(spans) => spans,
                    Err(err) => return bad(&err.to_string()),
                };
                match exporter.export(&spans) {
                    Ok(()) => ok(json!({"exported": spans.len()})),
                    Err(err) => bad(&err),
                }
            }
            GetMemoryGraph => {
                let filter = crate::memory_graph::MemoryFilter {
                    scope: parse_memory_scope(query_param(path, "scope").as_deref()),
                    kind: parse_memory_kind(query_param(path, "kind").as_deref()),
                    tag: query_param(path, "tag"),
                    include_inactive: query_param(path, "inactive").as_deref() == Some("1"),
                    limit: query_param(path, "limit")
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(0),
                };
                match self.controller.memory.graph(&filter) {
                    Ok(graph) => ok(json!(graph)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryDreams => {
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(20);
                match self.controller.memory.dreams(limit) {
                    Ok(runs) => ok(json!(runs)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryDreamsIdRestore => {
                let id = &parts[3];
                let runs = match self.controller.memory.dreams(0) {
                    Ok(runs) => runs,
                    Err(err) => return bad(&err.to_string()),
                };
                let Some(run) = runs.into_iter().find(|run| run.id == *id) else {
                    return not_found(id);
                };
                if !run.applied {
                    return bad("dream run was only a preview");
                }
                for entry in &run.preimages {
                    let _ = self.controller.memory.upsert(entry);
                }
                for created in &run.created {
                    let _ = self.controller.memory.retract(created);
                }
                ok(json!({
                    "id": id,
                    "restored": run.preimages.len(),
                    "retracted": run.created.len()
                }))
            }
            GetMemoryStats => match self.controller.memory.stats() {
                Ok(stats) => ok(json!(stats)),
                Err(err) => bad(&err.to_string()),
            },
            GetMemoryRecall => {
                let filter = crate::memory_graph::MemoryFilter {
                    scope: parse_memory_scope(query_param(path, "scope").as_deref()),
                    limit: query_param(path, "limit")
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(8),
                    ..crate::memory_graph::MemoryFilter::default()
                };
                match self
                    .controller
                    .memory
                    .recall(query_param(path, "q").as_deref().unwrap_or(""), &filter)
                {
                    Ok(hits) => ok(json!(hits)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryExplainId => {
                let id = &parts[3];
                match self.controller.memory.explain(id) {
                    Ok(explanation) => ok(json!(explanation)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryChainId => {
                let id = &parts[3];
                let to = query_param(path, "to");
                let depth = query_param(path, "depth")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(4);
                let nodes = query_param(path, "nodes")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(16);
                match self
                    .controller
                    .memory
                    .chain(id, to.as_deref(), depth, nodes)
                {
                    Ok(chain) => ok(json!(chain)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryLinks => {
                let direction = query_param(path, "direction").unwrap_or_else(|| "both".into());
                let parsed = match direction.as_str() {
                    "incoming" => crate::memory_graph::LinkDirection::Incoming,
                    "outgoing" => crate::memory_graph::LinkDirection::Outgoing,
                    _ => crate::memory_graph::LinkDirection::Both,
                };
                match self
                    .controller
                    .memory
                    .links(query_param(path, "from").as_deref().unwrap_or(""), parsed)
                {
                    Ok(links) => ok(json!(links)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryLinksRemove => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self.controller.memory.unlink(
                    payload["from"].as_str().unwrap_or(""),
                    payload["to"].as_str().unwrap_or(""),
                    parse_link_kind(payload["kind"].as_str().unwrap_or("relates_to")),
                ) {
                    Ok(()) => ok(json!({"removed": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryLinks => {
                let link: crate::memory_graph::MemoryLink = match serde_json::from_str(body) {
                    Ok(link) => link,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.memory.link(&link) {
                    Ok(saved) => (201, serde_json::to_string(&saved).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryEntriesIdRetract => {
                let id = &parts[3];
                match self.controller.memory.retract(id) {
                    Ok(()) => ok(json!({"id": id, "retracted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutMemoryEntriesId => {
                let id = &parts[3];
                let mut entry: crate::memory_graph::MemoryEntry = match serde_json::from_str(body) {
                    Ok(entry) => entry,
                    Err(err) => return bad(&err.to_string()),
                };
                entry.id = id.to_string();
                match self.controller.memory.upsert(&entry) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMemoryEntries => {
                let mut entry: crate::memory_graph::MemoryEntry = match serde_json::from_str(body) {
                    Ok(entry) => entry,
                    Err(err) => return bad(&err.to_string()),
                };
                entry.id.clear();
                match self.controller.memory.upsert(&entry) {
                    Ok(saved) => (201, serde_json::to_string(&saved).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeleteMemoryEntriesId => {
                let id = &parts[3];
                match self.controller.memory.delete(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetMemoryEntriesId => {
                let id = &parts[3];
                match self.controller.memory.get(id) {
                    Ok(Some(entry)) => ok(json!(entry)),
                    Ok(None) => not_found(id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetProjectsProjectForge => {
                let project_id = &parts[2];
                match self.controller.forge_settings(project_id) {
                    Ok(settings) => ok(json!(settings)),
                    Err(err) => bad(&err),
                }
            }
            PutProjectsProjectForge => {
                let project_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let current = match self.controller.forge_settings(project_id) {
                    Ok(current) => current,
                    Err(err) => return bad(&err),
                };
                let settings = crate::forge_store::ForgeSettings {
                    project_id: project_id.to_string(),
                    gitlab_project: payload["gitlab_project"].as_str().map(str::to_string),
                    token_var: payload["token_var"].as_str().map(str::to_string),
                    account: current.account,
                    default_branch: payload["default_branch"].as_str().map(str::to_string),
                    updated_at: current.updated_at,
                };
                match self.controller.save_forge_settings(&settings) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err),
                }
            }
            GetForgeWhoami => {
                let project = query_param(path, "project").unwrap_or_default();
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.whoami() {
                        Ok(identity) => ok(json!(identity)),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            GetForgeProjects => {
                let project = query_param(path, "project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let search = query_param(path, "search");
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.projects(search.as_deref(), page) {
                        Ok((items, next)) => ok(json!({"items": items, "next": next})),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            GetForgeIssues => {
                let project = query_param(path, "project").unwrap_or_default();
                let gitlab = query_param(path, "gitlab_project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let state = query_param(path, "state").unwrap_or_else(|| "all".into());
                let labels = query_param(path, "labels");
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.issues(&gitlab, &state, labels.as_deref(), page) {
                        Ok((items, next)) => ok(json!({"items": items, "next": next})),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            GetForgeMergeRequests => {
                let project = query_param(path, "project").unwrap_or_default();
                let gitlab = query_param(path, "gitlab_project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let state = query_param(path, "state").unwrap_or_else(|| "all".into());
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.merge_requests(&gitlab, &state, page) {
                        Ok((items, next)) => ok(json!({"items": items, "next": next})),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            GetForgeComments => {
                let project = query_param(path, "project").unwrap_or_default();
                let gitlab = query_param(path, "gitlab_project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let kind = query_param(path, "kind").unwrap_or_else(|| "issue".into());
                let iid: u64 = match query_param(path, "iid").and_then(|v| v.parse().ok()) {
                    Some(value) => value,
                    None => return bad("iid must be a number"),
                };
                let Some(kind) = crate::forge_store::ForgeLinkKind::parse(&kind) else {
                    return bad("kind must be issue or merge_request");
                };
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => {
                        let item = match kind {
                            crate::forge_store::ForgeLinkKind::Issue => {
                                crate::gitlab::ForgeItem::Issue
                            }
                            crate::forge_store::ForgeLinkKind::MergeRequest => {
                                crate::gitlab::ForgeItem::MergeRequest
                            }
                        };
                        match client.comments(&gitlab, item, iid, page) {
                            Ok((items, next)) => ok(json!({"items": items, "next": next})),
                            Err(err) => bad(&err.to_string()),
                        }
                    }
                    Err(err) => bad(&err),
                }
            }
            GetForgeBranches => {
                let project = query_param(path, "project").unwrap_or_default();
                let gitlab = query_param(path, "gitlab_project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.branches(&gitlab, page) {
                        Ok((items, next)) => ok(json!({"items": items, "next": next})),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardForgeLink => self.change_forge_link(parts[2], body, false),
            PostCardsCardForgeImport => self.change_forge_link(parts[2], body, true),
            GetCardsCardForge => {
                let card_id = &parts[2];
                match self.controller.forge_links_for_card(card_id) {
                    Ok(links) => ok(connected_forge::api_links(&links)),
                    Err(err) => bad(&err),
                }
            }
            GetCardsCardForgeActivity => {
                let card_id = &parts[2];
                match crate::forge_feed::activity_for_card(
                    &self.controller.board,
                    &self.controller.forge,
                    card_id,
                ) {
                    Ok(events) => ok(json!(events)),
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardForgeActivityEventRead => {
                let card_id = &parts[2];
                let event = &parts[5];
                match self.controller.forge.mark_feed_read(card_id, event) {
                    Ok(true) => ok(json!({"read": true})),
                    Ok(false) => not_found("No such forge event on this card"),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeActivity => {
                let project_id = &parts[2];
                match self.controller.feed_settings(project_id) {
                    Ok(settings) => ok(json!(settings)),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeSource => {
                let project_id = &parts[2];
                match self
                    .connected_forge_instances()
                    .and_then(|instances| self.controller.forge_feed_source(project_id, &instances))
                {
                    Ok(source) => ok(source),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeConnectedAccount => {
                self.read_connected_forge(parts[2], "whoami", path)
            }
            GetProjectsProjectForgeConnectedItems => {
                self.read_connected_forge(parts[2], parts[5], path)
            }
            ProjectsProjectForgeConnectedCredential => {
                self.connected_forge_credential(parts[2], method, path, body)
            }
            ProjectsProjectForgeGitlabCredential => self.project_forge_credential(
                crate::forge::ForgeKind::GitLab,
                parts[2],
                method,
                path,
                body,
            ),
            GetProjectsProjectForgeGithubIssues => {
                let project_id = &parts[2];
                let items = &parts[5];
                let kind = match *items {
                    "issues" => crate::forge_store::ForgeLinkKind::Issue,
                    "pulls" => crate::forge_store::ForgeLinkKind::MergeRequest,
                    _ => return not_found("Unknown GitHub item list"),
                };
                let page = query_param(path, "page")
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1);
                match self.controller.github_feed_items(project_id, kind, page) {
                    Ok(items) => ok(items),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeGithubWhoami => self
                .controller
                .github_account(parts[2])
                .map_or_else(|err| bad(&err), ok),
            ProjectsProjectForgeGithubCredential => self.project_forge_credential(
                crate::forge::ForgeKind::GitHub,
                parts[2],
                method,
                path,
                body,
            ),
            PutProjectsProjectForgeActivity => {
                let project_id = &parts[2];
                let Ok(settings) = serde_json::from_str(body) else {
                    return bad("Expected forge activity settings");
                };
                match self.controller.save_feed_settings(project_id, &settings) {
                    Ok(settings) => ok(json!(settings)),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgePeople => {
                let project_id = &parts[2];
                match self.controller.feed_people(project_id) {
                    Ok(people) => ok(people),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectForgePeopleValidate => {
                let project_id = &parts[2];
                let value: Value = serde_json::from_str(body).unwrap_or_default();
                match self.controller.feed_validate_user(
                    project_id,
                    value["host"].as_str().unwrap_or(""),
                    value["username"].as_str().unwrap_or(""),
                ) {
                    Ok(person) => ok(json!(person)),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeLinks => {
                let project_id = &parts[2];
                match self.controller.forge_links_for_project(project_id) {
                    Ok(links) => ok(connected_forge::api_links(&links)),
                    Err(err) => bad(&err),
                }
            }
            DeleteForgeLinksId => {
                let id = &parts[3];
                match self.controller.forge_unlink(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectForgeSync => {
                let project_id = &parts[2];
                match self.controller.forge_sync(project_id) {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err),
                }
            }
            GetGitOverview => {
                let project = query_param(path, "project").unwrap_or_default();
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(30);
                match crate::git_timeline::overview(&directory, false, limit) {
                    Ok(map) => ok(json!(map)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitTimeline => {
                let project = query_param(path, "project").unwrap_or_default();
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(40);
                let since = query_param(path, "since");
                let first_parent = query_param(path, "first_parent").as_deref() != Some("0");
                let branch = query_param(path, "branch");
                match crate::git_timeline::timeline(
                    &directory,
                    branch.as_deref(),
                    first_parent,
                    limit,
                    since.as_deref(),
                ) {
                    Ok(timeline) => ok(json!(timeline)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitCommit => {
                let project = query_param(path, "project").unwrap_or_default();
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                let sha = query_param(path, "sha").unwrap_or_default();
                match crate::git_timeline::commit_diff(&directory, &sha) {
                    Ok((summary, patch)) => ok(json!({"summary": summary, "patch": patch})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitFileHistory => {
                let project = query_param(path, "project").unwrap_or_default();
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(30);
                match crate::git_timeline::file_history(
                    &directory,
                    &query_param(path, "path").unwrap_or_default(),
                    limit,
                ) {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitBranches => {
                let project = query_param(path, "project").unwrap_or_default();
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                match crate::git_timeline::branches(&directory) {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitStashes => {
                let project = query_param(path, "project").unwrap_or_default();
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                match crate::git_timeline::stashes(&directory) {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostGitBranches => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let action = payload["action"].as_str().unwrap_or("");
                let name = payload["name"].as_str().unwrap_or("");
                let project = payload["project_id"].as_str().unwrap_or("");
                let directory = match self.controller.board.project(project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                let outcome = match action {
                    "create" => crate::git_timeline::write::create_branch(&directory, name),
                    "checkout_new" => {
                        crate::git_timeline::write::checkout_new_branch(&directory, name)
                    }
                    "checkout" => crate::git_timeline::write::checkout(&directory, name),
                    "delete" => crate::git_timeline::write::delete_branch(&directory, name),
                    _ => Err(crate::git_timeline::GitViewError::Invalid(
                        "action must be create, checkout_new, checkout or delete".into(),
                    )),
                };
                match outcome {
                    Ok(()) => ok(json!({"action": action, "branch": name, "done": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostGitStashes => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let action = payload["action"].as_str().unwrap_or("");
                let project = payload["project_id"].as_str().unwrap_or("");
                let directory = match self.controller.board.project(project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                let index = payload["index"].as_u64().unwrap_or(0);
                let outcome = match action {
                    "push" => crate::git_timeline::write::stash_push(
                        &directory,
                        payload["message"]
                            .as_str()
                            .unwrap_or("stashed from Entropy"),
                    ),
                    "apply" => crate::git_timeline::write::stash_apply(&directory, index),
                    "pop" => crate::git_timeline::write::stash_pop(&directory, index),
                    "drop" => crate::git_timeline::write::stash_drop(&directory, index),
                    _ => Err(crate::git_timeline::GitViewError::Invalid(
                        "action must be push, apply, pop or drop".into(),
                    )),
                };
                match outcome {
                    Ok(()) => ok(json!({"action": action, "index": index, "done": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCardWorktree => {
                let card_id = &parts[2];
                match self.controller.card_worktree(card_id) {
                    Ok(record) => ok(record),
                    Err(err) => bad(&err),
                }
            }
            DeleteCardsCardWorktree => {
                let card_id = &parts[2];
                let force = query_param(path, "force").as_deref() == Some("1");
                match self.controller.card_worktree_remove(card_id, force) {
                    Ok(()) => ok(json!({"card_id": card_id, "removed": true})),
                    Err(err) => bad(&err),
                }
            }
            GetReadiness => ok(self.controller.readiness()),
            GetPermissionsAgentSaved => {
                let agent = &parts[2];
                match self.controller.permissions.saved(agent) {
                    Ok(saved) => ok(json!({"agent": agent, "saved": saved})),
                    Err(err) => bad(&err),
                }
            }
            GetSkills => match self
                .controller
                .extensions
                .list(None, Some(crate::extension_catalog::ExtensionKind::Skill))
            {
                Ok(records) => ok(json!(records
                    .into_iter()
                    .filter(|r| !crate::skills_hub::is_managed(r))
                    .collect::<Vec<_>>())),
                Err(err) => bad(&err),
            },
            GetMcp => match self
                .controller
                .extensions
                .list(None, Some(crate::extension_catalog::ExtensionKind::Mcp))
            {
                Ok(records) => ok(json!(records)),
                Err(err) => bad(&err),
            },
            PostMcpIdConnect => {
                let id = &parts[2];
                match self.controller.mcp_connect(id) {
                    Ok(probe) => ok(json!(probe)),
                    Err(err) => bad(&err),
                }
            }
            PutMcpIdAccess => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.mcp_set_access(
                    id,
                    payload["tool"].as_str().unwrap_or(""),
                    payload["access"].as_str().unwrap_or(""),
                ) {
                    Ok(record) => ok(json!(record)),
                    Err(err) => bad(&err),
                }
            }
            GetRegistryStats => match self.controller.registry.stats() {
                Ok(stats) => ok(json!(stats)),
                Err(err) => bad(&err),
            },
            GetRegistrySearch => {
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(30);
                let offset = query_param(path, "offset")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
                match self.controller.registry.search(
                    query_param(path, "q").as_deref().unwrap_or(""),
                    query_param(path, "source").as_deref(),
                    query_param(path, "kind").as_deref(),
                    limit,
                    offset,
                ) {
                    Ok(entries) => ok(json!(entries)),
                    Err(err) => bad(&err),
                }
            }
            PostRegistrySync => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let offset = payload["offset"].as_u64().unwrap_or(0) as usize;
                let files = payload["files"].as_u64().unwrap_or(1) as usize;
                let report = match payload["source"].as_str().unwrap_or("") {
                    "skills.sh" => self.controller.registry.sync_skills(offset, files),
                    "mcp-registry" => self.controller.registry.sync_mcp_registry(
                        payload["search"].as_str(),
                        payload["cursor"].as_str(),
                        payload["limit"].as_u64().unwrap_or(50) as usize,
                    ),
                    "mcpmarket" => self.controller.registry.sync_mcp_market(offset, files),
                    _ => return bad("source must be skills.sh, mcp-registry or mcpmarket"),
                };
                ok(json!(report))
            }
            GetRegistrySkillsPreview => {
                match self
                    .controller
                    .registry
                    .preview_skill(query_param(path, "key").as_deref().unwrap_or(""))
                {
                    Ok(preview) => ok(json!(preview)),
                    Err(err) => bad(&err),
                }
            }
            PostRegistrySkillsImport => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let scope = parse_extension_scope(payload["scope"].as_str().unwrap_or("user"));
                match self
                    .controller
                    .import_skill(payload["key"].as_str().unwrap_or(""), scope)
                {
                    Ok(record) => (201, serde_json::to_string(&record).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            GetRegistryMcpDetail => {
                match self
                    .controller
                    .registry
                    .mcp_market_detail(query_param(path, "key").as_deref().unwrap_or(""))
                {
                    Ok(entry) => ok(json!(entry)),
                    Err(err) => bad(&err),
                }
            }
            PostRegistryMcpImport => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let scope = parse_extension_scope(payload["scope"].as_str().unwrap_or("user"));
                match self.controller.import_mcp(
                    payload["source"].as_str().unwrap_or(""),
                    payload["key"].as_str().unwrap_or(""),
                    scope,
                ) {
                    Ok(record) => (201, serde_json::to_string(&record).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            GetPlugins => match self.controller.plugins.list_public() {
                Ok(records) => ok(json!(records)),
                Err(err) => bad(&err.to_string()),
            },
            PostPluginsInstall => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match crate::plugin_package::install(
                    &self.controller.plugins,
                    payload["path"].as_str(),
                    payload["git_url"].as_str(),
                ) {
                    Ok(record) => (201, record_json(record)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPlugins => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let manifest: crate::plugin_api::PluginManifest =
                    match serde_json::from_value(payload["manifest"].clone()) {
                        Ok(manifest) => manifest,
                        Err(err) => return bad(&err.to_string()),
                    };
                match self.controller.plugins.upsert(
                    &manifest,
                    payload["source"].as_str().unwrap_or(""),
                    &payload.get("config").cloned().unwrap_or(json!({})),
                ) {
                    Ok(record) => (201, record_json(record)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPluginsIdEnable => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let granted: Vec<String> =
                    match serde_json::from_value(payload["capabilities"].clone()) {
                        Ok(granted) => granted,
                        Err(_) => return bad("capabilities must be an array of grant names"),
                    };
                match self.controller.plugins.enable_reviewed(
                    id,
                    payload["trusted"].as_bool().unwrap_or(false),
                    &granted,
                    payload["revision"].as_str(),
                    payload["allow_process"].as_bool().unwrap_or(false),
                ) {
                    Ok(record) => (200, record_json(record)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPluginsIdDisable => {
                let id = &parts[2];
                match self.controller.plugins.set_enabled(id, false) {
                    Ok(record) => (200, record_json(record)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutPluginsIdConfig => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.plugins.set_config(id, &payload["config"]) {
                    Ok(record) => ok(json!(record)),
                    Err(ref err @ crate::plugin_api::PluginError::Config(ref diagnostics)) => (
                        400,
                        json!({"error": err.to_string(), "diagnostics": diagnostics}).to_string(),
                    ),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeletePluginsId => {
                let id = &parts[2];
                match self.controller.plugins.delete(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPluginsIdUi => {
                let id = &parts[2];
                if body.len() > 128 * 1024 {
                    return bad("panel request exceeds size limit");
                }
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.plugins.panel_call(
                    id,
                    payload["revision"].as_str().unwrap_or_default(),
                    payload["panel"].as_str().unwrap_or_default(),
                    payload["method"].as_str().unwrap_or_default(),
                    &payload["params"],
                ) {
                    Ok(result) => ok(json!({"result":result})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetPluginsIdReceipts => {
                let id = &parts[2];
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(50);
                match self.controller.plugins.receipts(Some(id), limit) {
                    Ok(receipts) => ok(json!(receipts)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetPluginsIdStorage => {
                let id = &parts[2];
                let scope = query_param(path, "scope").unwrap_or_else(|| "global".into());
                match self.controller.plugins.storage_list(id, &scope) {
                    Ok(pairs) => {
                        let rows: Vec<Value> = pairs
                            .into_iter()
                            .map(|(key, value)| json!({"key": key, "value": value}))
                            .collect();
                        ok(json!(rows))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutPluginsIdStorage => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let scope = payload["scope"].as_str().unwrap_or("global");
                match payload["entries"].as_object() {
                    Some(entries) => {
                        let mut stored = 0;
                        for (key, value) in entries {
                            match self.controller.plugins.storage_set(id, scope, key, value) {
                                Ok(()) => stored += 1,
                                Err(err) => return bad(&err.to_string()),
                            }
                        }
                        ok(json!({"id": id, "stored": stored}))
                    }
                    None => bad("entries object is required"),
                }
            }
            PostPluginsIdCall => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let function = payload["function"].as_str().unwrap_or("");
                if function.trim().is_empty() {
                    return bad("function is required");
                }
                let arguments = payload.get("arguments").cloned().unwrap_or(json!({}));
                match self
                    .controller
                    .plugins
                    .call_function(id, function, &arguments)
                {
                    Ok(result) => ok(json!({"result": result})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetPluginsReceipts => {
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(50);
                match self.controller.plugins.receipts(None, limit) {
                    Ok(receipts) => ok(json!(receipts)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPluginsEmit => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let event = payload["event"].as_str().unwrap_or("");
                if !crate::plugin_api::known_event(event) {
                    return bad(&format!("unknown plugin event '{event}'"));
                }
                let control = payload["control"]
                    .as_bool()
                    .unwrap_or_else(|| crate::plugin_api::CONTROL_EVENTS.contains(&event));
                let allowed = if control {
                    crate::plugin_api::CONTROL_EVENTS
                } else {
                    crate::plugin_api::OBSERVER_EVENTS
                };
                if !allowed.contains(&event) {
                    return bad("event is not available for this hook kind");
                }
                let envelope = crate::plugin_api::envelope(
                    event,
                    payload.get("data").cloned().unwrap_or(json!({})),
                );
                let http = envelope["project_id"].as_str().is_none_or(|project| {
                    let run = crate::run_context::RunContext::permission_probe(
                        self.controller.platform_capabilities(),
                        project,
                    );
                    crate::tool_call_policy::plugin_http_allowed(
                        &run,
                        Some(&self.controller.board),
                        &crate::tools::ToolEgress {
                            policy: crate::tools::NetworkPolicy::Online,
                        },
                    )
                });
                let outcome = self
                    .controller
                    .plugins
                    .emit_with_http(event, &envelope, control, http);
                ok(json!(outcome))
            }
            GetModelRoutes => {
                let project = query_param(path, "project");
                match self.controller.routes.list(project.as_deref()) {
                    Ok(routes) => ok(json!(routes)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostModelRoutes => {
                let route: crate::model_routing::ModelRoute = match serde_json::from_str(body) {
                    Ok(route) => route,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.routes.upsert(&route) {
                    Ok(saved) => (201, serde_json::to_string(&saved).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetModelRoutesKey => {
                let key = &parts[2];
                match self.controller.routes.get(key) {
                    Ok(Some(route)) => ok(json!(route)),
                    Ok(None) => not_found(key),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeleteModelRoutesKey => {
                let key = &parts[2];
                match self.controller.routes.delete(key) {
                    Ok(()) => ok(json!({"key": key, "deleted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetChatAttachments => {
                let session = query_param(path, "session");
                match self.controller.attachments.list(session.as_deref()) {
                    Ok(records) => ok(json!(records)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetAttachmentsId => {
                let id = &parts[2];
                match self.controller.attachments.get(id) {
                    Ok(Some(record)) => ok(json!(record)),
                    Ok(None) => not_found(id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostChatAttachments => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.attachments.attach(
                    payload["session_id"].as_str().unwrap_or("chat"),
                    payload["name"].as_str().unwrap_or(""),
                    payload["mime"]
                        .as_str()
                        .unwrap_or("application/octet-stream"),
                    payload["data"].as_str().unwrap_or(""),
                ) {
                    Ok(record) => (201, serde_json::to_string(&record).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeleteChatAttachmentsId => {
                let id = &parts[3];
                match self.controller.attachments.remove(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetConcurrency => match self.controller.gate.status_all() {
                Ok(rows) => ok(json!(rows)),
                Err(err) => bad(&err.to_string()),
            },
            PutConcurrencyId => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let max = match &payload["max"] {
                    Value::Null => None,
                    value => match value.as_u64() {
                        Some(max) if max <= 10_000 => Some(max),
                        _ => return bad("max must be a positive integer (0 pauses the provider)"),
                    },
                };
                let known = self
                    .controller
                    .providers
                    .get(id)
                    .map(|found| found.is_some())
                    .unwrap_or(false);
                if !known {
                    return not_found(id);
                }
                match self.controller.gate.set_limit(id, max) {
                    Ok(()) => ok(json!({"provider_id": id, "max": max})),
                    Err(err) => bad(&err),
                }
            }
            GetQueue => match self.controller.queue.depths() {
                Ok(rows) => {
                    let items: Vec<Value> = rows
                        .into_iter()
                        .map(|(provider_id, depth)| {
                            // Items in drain order, so the operator can
                            // cancel one with DELETE /api/queue/:id.
                            let items: Vec<Value> = self
                                .controller
                                .queue
                                .items(&provider_id)
                                .unwrap_or_default()
                                .iter()
                                .map(crate::provider_queue::item_view)
                                .collect();
                            json!({"provider_id": provider_id, "depth": depth, "items": items})
                        })
                        .collect();
                    ok(json!(items))
                }
                Err(err) => bad(&err.to_string()),
            },
            PostQueueDrain => match self.controller.drain_provider_queues() {
                Ok(report) => ok(report),
                Err(err) => bad(&err),
            },
            DeleteQueueId => {
                let id = &parts[2];
                match self.controller.cancel_queue_item(id) {
                    Ok(removed) => ok(json!({"id": id, "removed": removed})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMaintenancePrune => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let days = payload["keep_days"].as_u64().unwrap_or(30).clamp(1, 3650);
                match self.controller.prune_history(days) {
                    Ok(report) => ok(json!(report)),
                    Err(err) => bad(&err),
                }
            }
            GetLsp => {
                let rows = crate::lsp::installed_status(&self.controller.lsp);
                let overrides = self.controller.lsp.overrides().unwrap_or_default();
                ok(json!({"servers": rows, "overrides": overrides}))
            }
            PutLspLanguage => {
                let language = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let value = crate::lsp::LanguageOverride {
                    language: language.to_string(),
                    command: payload["command"].as_str().map(str::to_string),
                    enabled: payload["enabled"].as_bool().unwrap_or(true),
                };
                match self.controller.lsp.set_override(&value) {
                    Ok(()) => ok(json!(value)),
                    Err(err) => bad(&err),
                }
            }
            GetProvidersPresets => ok(json!(crate::provider_presets::presets())),
            GetProvidersPresetsOauth => ok(json!(crate::provider_presets::oauth_flows())),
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
            GetSessionsSessionApprovalReview => {
                match self.approval_principal_role(token) {
                    Ok(None) => {
                        return (
                            401,
                            json!({"error":"Sign in to view the approval."}).to_string(),
                        )
                    }
                    Ok(Some(role)) if role >= crate::auth::Role::Operator => {}
                    Ok(Some(_)) => {
                        return (
                            403,
                            json!({"error":"An Operator role is required."}).to_string(),
                        )
                    }
                    Err(refusal) => return refusal,
                }
                let session = &parts[2];
                let id = &parts[4];
                let entries = match self.controller.sessions.recorded_transcript(session) {
                    Ok(entries) => entries,
                    Err(err) => return bad(&err.to_string()),
                };
                let found = entries.iter().find_map(|entry| {
                    let info = Self::transcript_approval(entry)?;
                    (info["request_id"].as_str() == Some(id)).then_some(info)
                });
                let Some(info) = found else {
                    return not_found("No approval for this transcript.");
                };
                match self
                    .controller
                    .permissions
                    .transcript_review(Self::approval_session(&info, session), id)
                {
                    Ok(Some(review)) => ok(json!(review)),
                    Ok(None) => not_found("No decided proposal for this approval."),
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
            GetToolsCatalogue => {
                let project = query_param_text(path, "project");
                let profile = query_param_text(path, "profile");
                tool_catalogue::catalogue(&self.controller, project.as_deref(), profile.as_deref())
                    .map_or_else(|err| bad(&err), ok)
            }
            GetTools => {
                if self.controller.on_phone() {
                    return ok(json!(crate::tools::ToolRegistry::for_platform(
                        self.controller.platform
                    )
                    .names()
                    .into_iter()
                    .filter(|name| !crate::working_context::is_tool(name))
                    .filter_map(crate::tools::schema)
                    .collect::<Vec<_>>()));
                }
                let project = query_param(path, "project");
                let mut tools = crate::tools::schemas();
                tools.retain(|schema| {
                    !schema["name"]
                        .as_str()
                        .is_some_and(crate::working_context::is_tool)
                });
                match self
                    .controller
                    .plugins
                    .tool_registrations(project.as_deref())
                {
                    Ok(registrations) => tools.extend(
                        registrations
                            .iter()
                            .map(crate::plugin_api::PluginRegistration::tool_schema),
                    ),
                    Err(err) => return bad(&err.to_string()),
                }
                ok(json!(tools))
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
            PostChat => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let selection = match chat_selection(&payload) {
                    Ok(selection) => selection,
                    Err(err) => return bad(err),
                };
                let attachments = match self.chat_attachments(&payload) {
                    Ok(records) => records,
                    Err(err) => return bad(&err),
                };
                match self.controller.chat_with(
                    payload["project_id"].as_str().unwrap_or(""),
                    payload["session_id"].as_str(),
                    payload["input"].as_str().unwrap_or(""),
                    selection,
                    &attachments,
                    None,
                    payload["profile_id"].as_str(),
                ) {
                    Ok(response) => ok(json!(response)),
                    Err(err) => bad(&err),
                }
            }
            PostChatEditorId => {
                let id = &parts[3];
                let reply = match serde_json::from_str(body) {
                    Ok(reply) => reply,
                    Err(_) => return bad("invalid editor result"),
                };
                if self.editor_requests.answer(id, reply) {
                    ok(json!({"accepted":true}))
                } else {
                    not_found("editor request not pending or result is too large")
                }
            }
            PutSessionsIdProfile => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or_default();
                let Some(profile) = payload["profile_id"].as_str() else {
                    return bad("Select a profile.");
                };
                match self.controller.switch_chat_profile(id, profile) {
                    Ok(session) => ok(json!(session)),
                    Err(err) => bad(&err),
                }
            }
            GetAgentsDefinitionsGlobal => match self.controller.agents.global_agents() {
                Ok(agents) => ok(json!(agents)),
                Err(err) => bad(&err),
            },
            PatchAgentsDefinitions | PatchProjectsProjectAgents => {
                use crate::agents::{AgentDefinition, AgentScope};
                let definition: AgentDefinition = match serde_json::from_str(body) {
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
                match self.controller.replace_named_agent(&definition) {
                    Ok(true) => ok(json!(definition)),
                    Ok(false) => not_found("No named agent is stored in this exact scope."),
                    Err(err) => bad(&err),
                }
            }
            PostAgentsDefinitionsGlobal => {
                let definition: crate::agents::AgentDefinition = match serde_json::from_str(body) {
                    Ok(definition) => definition,
                    Err(err) => return bad(&err.to_string()),
                };
                if let Err(err) = self.controller.validate_agent_phase_targets(&definition) {
                    return bad(&err);
                }
                match self.controller.agents.upsert_global(&definition) {
                    Ok(agent) => (201, serde_json::to_string(&agent).unwrap_or_default()),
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
                match self.controller.create_named_agent(&definition) {
                    Ok(agent) => (201, json!(agent).to_string()),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectAgents => {
                let project_id = &parts[2];
                match self.controller.agents.list_for_project(project_id) {
                    Ok(agents) => ok(json!(agents)),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectAgents => {
                let project_id = &parts[2];
                let mut definition: crate::agents::AgentDefinition =
                    match serde_json::from_str(body) {
                        Ok(definition) => definition,
                        Err(err) => return bad(&err.to_string()),
                    };
                definition.scope = crate::agents::AgentScope::Project(project_id.to_string());
                if let Err(err) = self.controller.validate_agent_phase_targets(&definition) {
                    return bad(&err);
                }
                match self.controller.agents.upsert(&definition) {
                    Ok(agent) => (201, serde_json::to_string(&agent).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            DeleteAgentsName => {
                let name = &parts[2];
                let scope = query_param(path, "scope").unwrap_or_else(|| "user".to_string());
                let parsed = if scope == "global" {
                    crate::agents::AgentScope::Global
                } else {
                    crate::agents::AgentScope::Project(scope)
                };
                match self.controller.agents.remove(name, parsed) {
                    Ok(()) => ok(json!({"name": name, "deleted": true})),
                    Err(err) => bad(&err),
                }
            }
            GetProviders => match self.controller.providers.list() {
                Ok(providers) => ok(json!(providers
                    .iter()
                    .map(provider_view)
                    .collect::<Vec<_>>())),
                Err(err) => bad(&err.to_string()),
            },
            PostProviders => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let auth = match parse_auth_source(&payload["auth"], Some(&self.controller.secrets))
                {
                    Ok(auth) => auth,
                    Err(err) => return bad(&err),
                };
                let kind = if payload["kind"].as_str() == Some("local") {
                    crate::provider_config::ProviderKind::Local
                } else {
                    crate::provider_config::ProviderKind::Hosted
                };
                use crate::provider_config::ProviderProtocol;
                let protocol = match payload["protocol"].as_str() {
                    Some("anthropic") => ProviderProtocol::Anthropic,
                    Some("gemini") => ProviderProtocol::Gemini,
                    _ => ProviderProtocol::OpenAI,
                };
                match self.controller.providers.create_with_protocol(
                    payload["name"].as_str().unwrap_or(""),
                    kind,
                    payload["model"].as_str().unwrap_or(""),
                    payload["endpoint"].as_str(),
                    auth,
                    protocol,
                ) {
                    Ok(provider) => {
                        let _ = self.controller.refresh_provider_models(&provider.id);
                        let saved = self
                            .controller
                            .providers
                            .get(&provider.id)
                            .ok()
                            .flatten()
                            .unwrap_or(provider);
                        (201, provider_view(&saved).to_string())
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutProvidersId => {
                let id = &parts[2];
                let mut payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                if !payload.is_object() {
                    return bad("expected a provider object");
                }
                if payload["id"].is_null() {
                    payload["id"] = json!(id);
                }
                if payload["id"].as_str() != Some(id) {
                    return bad("provider ID does not match the request path");
                }
                let lock = match self.controller.providers.oauth_lock(id) {
                    Ok(lock) => lock,
                    Err(err) => return bad(&err.to_string()),
                };
                let Ok(_locked) = lock.lock() else {
                    return bad("Could not lock provider settings.");
                };
                // Older clients keep the discovered model metadata they omit.
                let existing = match self.controller.providers.get(id) {
                    Ok(existing) => existing,
                    Err(err) => return bad(&err.to_string()),
                };
                if let Some(existing) = existing.as_ref() {
                    // Catalogue provenance is recorded only by the controller.
                    payload["model_source"] = json!(existing.model_source);
                    if payload.get("context_windows").is_none() {
                        payload["context_windows"] = json!(existing.context_windows);
                    }
                    if payload.get("modalities").is_none() {
                        payload["modalities"] = json!(existing.modalities);
                    }
                    if payload.get("models_dev_provider").is_none() {
                        payload["models_dev_provider"] = json!(existing.models_dev_provider);
                    }
                }
                let requested_auth = payload["auth"]["type"].as_str().unwrap_or("");
                if let Some(existing) = existing.filter(|p| p.auth.oauth_preset().is_some()) {
                    if payload["endpoint"].as_str() != existing.endpoint.as_deref()
                        || payload["protocol"] != json!(existing.protocol)
                        || payload["kind"] != json!(existing.kind)
                        || !matches!(requested_auth, "oauth" | "antigravity")
                    {
                        return bad(
                            "OAuth provider kind, endpoint, protocol and sign-in type cannot change",
                        );
                    }
                    // Preserve the controller-owned sign-in. Never accept a
                    // credential or routing context resubmitted by a client.
                    payload["auth"] = json!(existing.auth);
                } else if matches!(requested_auth, "oauth" | "antigravity") {
                    return bad("use provider sign-in to connect an OAuth provider");
                } else {
                    payload["model_source"] = Value::Null;
                }
                let config: crate::provider_config::ProviderConfig =
                    match serde_json::from_value(payload) {
                        Ok(config) => config,
                        Err(err) => return bad(&err.to_string()),
                    };
                match self.controller.providers.upsert(&config) {
                    Ok(provider) => ok(provider_view(&provider)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeleteProvidersId => {
                let id = &parts[2];
                let revocation = self
                    .controller
                    .providers
                    .get(id)
                    .ok()
                    .flatten()
                    .filter(|provider| provider.auth.oauth_preset().is_some())
                    .and_then(|_| {
                        self.provider_sign_ins
                            .sign_out(&self.controller.providers, id)
                            .ok()
                    });
                match self.controller.providers.delete(id) {
                    Ok(()) => {
                        let mut body = json!({"id": id, "deleted": true});
                        if let Some(revocation) = revocation {
                            body["sign_out"] = revocation;
                        }
                        ok(body)
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetProvidersIdAuth => {
                let id = &parts[2];
                match self.controller.providers.auth_status(id) {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetProvidersIdModels => {
                let id = &parts[2];
                match self.controller.providers.get(id) {
                    Ok(Some(provider)) => ok(json!(provider.models)),
                    Ok(None) => not_found(id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostProvidersIdModelsRefresh => {
                let id = &parts[2];
                match self.controller.refresh_provider_models(id) {
                    Ok(probe) => {
                        let models = self
                            .controller
                            .providers
                            .get(id)
                            .ok()
                            .flatten()
                            .map(|provider| provider.models)
                            .unwrap_or_default();
                        ok(json!({
                            "id": id, "ok": probe.ok, "status": probe.status,
                            "models": models, "error": probe.error
                        }))
                    }
                    Err(err) => bad(&err),
                }
            }
            PostProvidersIdTest => {
                let id = &parts[2];
                match self.controller.test_provider(id) {
                    Ok(probe) => {
                        let status = self.controller.providers.auth_status(id).unwrap_or(
                            crate::provider_config::AuthStatus::Missing {
                                source: "unknown".to_string(),
                            },
                        );
                        ok(json!({
                            "id": id, "ok": probe.ok, "status": probe.status,
                            "auth": status, "models": probe.models, "error": probe.error
                        }))
                    }
                    Err(err) => bad(&err),
                }
            }
            GetExtensions => {
                let scope = query_param(path, "scope");
                let kind = query_param(path, "kind").map(|value| {
                    if value == "mcp" {
                        crate::extension_catalog::ExtensionKind::Mcp
                    } else {
                        crate::extension_catalog::ExtensionKind::Skill
                    }
                });
                match self.controller.extensions.list(scope.as_deref(), kind) {
                    Ok(mut records) => {
                        for record in records
                            .iter_mut()
                            .filter(|record| crate::skills_hub::is_managed(record))
                        {
                            record
                                .config
                                .as_object_mut()
                                .expect("hub config")
                                .remove("instructions");
                        }
                        ok(json!(records))
                    }
                    Err(err) => bad(&err),
                }
            }
            PostExtensions => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let kind = if payload["kind"].as_str() == Some("mcp") {
                    crate::extension_catalog::ExtensionKind::Mcp
                } else {
                    crate::extension_catalog::ExtensionKind::Skill
                };
                let scope = parse_extension_scope(payload["scope"].as_str().unwrap_or("user"));
                match self.controller.extensions.add_catalog(
                    kind,
                    payload["name"].as_str().unwrap_or(""),
                    payload["source"].as_str().unwrap_or(""),
                    scope,
                    payload["config"].clone(),
                ) {
                    Ok(record) => (201, serde_json::to_string(&record).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            PutExtensionsIdConfig => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .extensions
                    .set_config(id, payload["config"].clone())
                {
                    Ok(record) => ok(json!(record)),
                    Err(err) => bad(&err),
                }
            }
            PostExtensionsIdInstall => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self.controller.extensions.install(
                    id,
                    payload["trusted"].as_bool().unwrap_or(false),
                    payload["note"].as_str().unwrap_or(""),
                ) {
                    Ok(record) => ok(json!(record)),
                    Err(err) => bad(&err),
                }
            }
            PostExtensionsIdEnable => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self
                    .controller
                    .extensions
                    .set_enabled(id, payload["enabled"].as_bool().unwrap_or(true))
                {
                    Ok(record) => ok(json!(record)),
                    Err(err) => bad(&err),
                }
            }
            PostExtensionsIdTest => {
                let id = &parts[2];
                match self.controller.extensions.test(id) {
                    Ok(result) => ok(json!(result)),
                    Err(err) => bad(&err),
                }
            }
            DeleteExtensionsId => {
                let id = &parts[2];
                match self.controller.extensions.remove(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectSections => {
                let project_id = &parts[2];
                match self.controller.sections.list(project_id) {
                    Ok(sections) => ok(json!(sections)),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectSections => {
                let project_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let status = parse_card_status(payload["status"].as_str().unwrap_or("ready"));
                match self.controller.sections.create(
                    project_id,
                    payload["name"].as_str().unwrap_or(""),
                    status,
                    payload["position"].as_i64().unwrap_or(0) as i32,
                ) {
                    Ok(section) => (201, serde_json::to_string(&section).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            DeleteSectionsSectionId => {
                let section_id = &parts[2];
                match self.controller.sections.delete(section_id) {
                    Ok(()) => ok(json!({"id": section_id, "deleted": true})),
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardMove => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let status = parse_card_status(payload["status"].as_str().unwrap_or("ready"));
                match self
                    .controller
                    .board
                    .move_card_status(card_id, status)
                    .and_then(|card| self.controller.end_moved_card(card))
                {
                    Ok(card) => {
                        if matches!(
                            status,
                            crate::board::CardStatus::Paused
                                | crate::board::CardStatus::Canceled
                                | crate::board::CardStatus::Blocked
                        ) {
                            if let Err(error) = self.controller.stop_card_sessions(card_id) {
                                return bad(&error);
                            }
                        }
                        ok(self.card_payload(&card))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetFsRoots => ok(json!(self.controller.explorer.roots())),
            GetFsBrowse => {
                let path = query_param_text(path, "path").unwrap_or_default();
                match self.controller.explorer.browse(&path) {
                    Ok(entries) => ok(json!(entries)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetFsEnrollment => {
                let path = query_param_text(path, "path").unwrap_or_default();
                match self.controller.folder_enrollment(&path) {
                    Ok(enrollment) => ok(json!(enrollment)),
                    Err(err) => bad(&err),
                }
            }
            GetFsProject => {
                let project_id = query_param(path, "project").unwrap_or_default();
                let rel = query_param_text(path, "path").unwrap_or_default();
                if self.controller.on_phone()
                    && !rel.is_empty()
                    && !crate::policy::canonical_path(&rel)
                {
                    return bad("Expected a path in the phone workspace.");
                }
                let root = self
                    .controller
                    .board
                    .project(&project_id)
                    .map_err(|err| err.to_string())
                    .and_then(|project| self.controller.workspace_root(&project));
                match root {
                    Ok(Some(directory)) => {
                        match self.controller.explorer.list_project(&directory, &rel) {
                            Ok(entries) => ok(json!(entries)),
                            Err(err) => bad(&err.to_string()),
                        }
                    }
                    Ok(None) => bad("project has no enrolled directory"),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetFsRead => {
                let project_id = query_param(path, "project").unwrap_or_default();
                let rel = query_param_text(path, "path").unwrap_or_default();
                if self.controller.on_phone() && !crate::policy::canonical_path(&rel) {
                    return bad("Expected a path in the phone workspace.");
                }
                let root = self
                    .controller
                    .board
                    .project(&project_id)
                    .map_err(|err| err.to_string())
                    .and_then(|project| self.controller.workspace_root(&project));
                match root {
                    Ok(Some(directory)) => {
                        match self
                            .controller
                            .explorer
                            .read_project(&directory, &rel, 65_536)
                        {
                            Ok((text, truncated)) => {
                                ok(json!({"path": rel, "text": text, "truncated": truncated}))
                            }
                            Err(err) => bad(&err.to_string()),
                        }
                    }
                    Ok(None) => bad("project has no enrolled directory"),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostProjectsClone => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let name = payload["name"].as_str().unwrap_or("");
                let url = payload["git_url"].as_str().unwrap_or("");
                if self.controller.on_phone() {
                    return self
                        .controller
                        .create_phone_project(name, Some(url))
                        .map_or_else(|err| bad(&err), |project| (201, json!(project).to_string()));
                }
                match crate::git_projects::clone(&self.controller.board, name, url) {
                    Ok(project) => (201, serde_json::to_string(&project).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostProjectsProjectLocation => {
                let project_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let directory = payload["directory"].as_str().unwrap_or("");
                let create_agents_md = match payload.get("create_agents_md") {
                    Some(Value::Bool(value)) => *value,
                    None => false,
                    _ => return bad("create_agents_md must be a boolean"),
                };
                match payload.get("initialize_git") {
                    Some(Value::Bool(true)) => {
                        return match self.controller.initialize_project_folder(
                            project_id,
                            directory,
                            create_agents_md,
                        ) {
                            Ok(project) => ok(json!(project)),
                            Err(err) => bad(&err),
                        };
                    }
                    None | Some(Value::Bool(false)) => {}
                    _ => return bad("initialize_git must be a boolean"),
                }
                if create_agents_md {
                    return match self.controller.locate_with_guidance(project_id, directory) {
                        Ok(project) => ok(json!(project)),
                        Err(err) => bad(&err),
                    };
                }
                match crate::git_projects::locate(&self.controller.board, project_id, directory) {
                    Ok(project) => ok(json!(project)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetProjectsProjectGitRemotes => {
                let project = match self.controller.board.project(parts[2]) {
                    Ok(project) => project,
                    Err(_) => return not_found("Project not found."),
                };
                match crate::git_projects::enrolled_remotes(&project) {
                    Some(remotes) => ok(json!(remotes)),
                    None => not_found("Enrolled Git checkout is unavailable."),
                }
            }
            GetProjectsProjectCards => {
                let project_id = &parts[2];
                match self.controller.board.cards(project_id) {
                    Ok(cards) => ok(json!(cards
                        .iter()
                        .map(|card| self.card_with_forge_wait(card))
                        .collect::<Vec<_>>())),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostProjectsProjectCards => {
                let project_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(_) => return bad("invalid JSON"),
                };
                let title = payload["title"].as_str().unwrap_or("");
                let body_text = payload["body"].as_str().unwrap_or("");
                let priority = payload["priority"].as_i64().unwrap_or(0) as i32;
                let deps: Vec<String> = payload["dependencies"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let dep_refs: Vec<&str> = deps.iter().map(String::as_str).collect();
                match self
                    .controller
                    .board
                    .create_card(project_id, title, body_text, priority, &dep_refs)
                {
                    Ok(card) => (201, self.card_payload(&card).to_string()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCard => {
                let card_id = &parts[2];
                // Polling must not write an inspect event on every refresh.
                match self.controller.board.card(card_id) {
                    Ok(card) => ok(self.card_with_forge_wait(&card)),
                    Err(err) => not_found(&err.to_string()),
                }
            }
            PutCardsCardProfile => {
                let card_id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or_default();
                let result = (|| -> Result<_, String> {
                    let card = self
                        .controller
                        .board
                        .card(card_id)
                        .map_err(|err| err.to_string())?;
                    let id = payload["profile_id"]
                        .as_str()
                        .ok_or("Select an owner profile.")?;
                    self.controller.active_profile(&card.project_id, id)?;
                    self.controller
                        .board
                        .set_owner_profile(card_id, id)
                        .map_err(|err| err.to_string())
                })();
                match result {
                    Ok(card) => ok(self.card_with_forge_wait(&card)),
                    Err(err) => bad(&err),
                }
            }
            GetCardsCardPublish => {
                let card_id = &parts[2];
                match self.controller.board.publication(card_id) {
                    Ok(row) => ok(row.map_or(Value::Null, |row| row.summary())),
                    Err(err) => not_found(&err.to_string()),
                }
            }
            PostCardsCardPublishRetry => {
                let card_id = &parts[2];
                let action = &parts[4];
                if serde_json::from_str::<Value>(body)
                    .ok()
                    .and_then(|v| v["confirm"].as_bool())
                    != Some(true)
                {
                    return bad("Confirm the publication action first.");
                }
                let Ok(_guard) = self.controller.publish_gate.try_lock() else {
                    return (409, json!({"error": "Publication is in progress. Try again after the current step."}).to_string());
                };
                match self
                    .controller
                    .board
                    .publication_action(card_id, *action == "retry")
                {
                    Ok(row) => ok(row.summary()),
                    Err(crate::board::BoardError::NotFound(err)) => not_found(&err),
                    Err(err) => (409, json!({"error": err.to_string()}).to_string()),
                }
            }
            PostCardsCardInspect => {
                let card_id = &parts[2];
                match self.controller.board.inspect(card_id) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => not_found(&err.to_string()),
                }
            }
            GetCardsCardEvents => {
                let card_id = &parts[2];
                match self.controller.board.events(card_id) {
                    Ok(events) => ok(json!(events)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCardAttempts => {
                let card_id = &parts[2];
                match self.controller.board.attempts(card_id) {
                    Ok(attempts) => ok(json!(attempts)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostTick => {
                #[derive(serde::Deserialize)]
                struct TickRequest {
                    project_id: String,
                    #[serde(default)]
                    external_worker: bool,
                }
                let request: TickRequest = match serde_json::from_str(body) {
                    Ok(request) => request,
                    Err(err) => return bad(&err.to_string()),
                };
                let result = if request.external_worker {
                    self.controller.tick_external(&request.project_id)
                } else {
                    self.controller.tick(&request.project_id)
                };
                match result {
                    Ok(report) => ok(json!(report)),
                    Err(err) => bad(&err),
                }
            }
            GetBoard => {
                let project_id = crate::server::query_param(path, "project").unwrap_or_default();
                let cards = self.controller.board.cards(&project_id).unwrap_or_default();
                let decisions: Vec<Value> = self
                    .controller
                    .dispatcher
                    .plan(&project_id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| match d {
                        Decision::Reserved { card_id, .. } => {
                            json!({"card_id": card_id, "decision": "reserved"})
                        }
                        Decision::Waiting { card_id, reason } => {
                            json!({"card_id": card_id, "decision": "waiting", "reason": format!("{reason:?}")})
                        }
                    })
                    .collect();
                let cards: Vec<_> = cards
                    .iter()
                    .map(|card| self.card_with_forge_wait(card))
                    .collect();
                ok(json!({"cards": cards, "decisions": decisions}))
            }
            GetProjectsProjectSettings => {
                let project_id = &parts[2];
                let board = &self.controller.board;
                let configuration = if method == "GET" {
                    board
                        .project_configuration(project_id)
                        .map_err(|error| error.to_string())
                } else {
                    let mut payload =
                        match serde_json::from_str::<serde_json::Map<String, Value>>(body) {
                            Ok(payload) => payload,
                            Err(err) => return bad(&err.to_string()),
                        };
                    if self.controller.on_phone() {
                        if payload
                            .get("formatters")
                            .is_some_and(|value| value != &json!({}) && value != &json!([]))
                            || payload.get("verification_command").is_some_and(|value| {
                                !value.is_null()
                                    && value.as_str().is_none_or(|s| !s.trim().is_empty())
                            })
                        {
                            return bad(crate::platform::PHONE_REFUSAL);
                        }
                        payload.remove("formatters");
                        payload.remove("verification_command");
                    }
                    let mode = match payload.remove("publish_policy") {
                        Some(value) => match value.as_str().and_then(crate::policy::Policy::from_key) {
                            Some(mode) => Some(mode),
                            None => return bad("publish_policy must be patch_only, draft_pr, approval, or auto_merge"),
                        },
                        None => None,
                    };
                    if payload.contains_key("auto_review_binding") {
                        return bad("auto_review_binding is set by the controller.");
                    }
                    let reviewer = match payload.get("auto_review_profile") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(id)) => Some(id.to_owned()),
                        Some(_) => return bad("auto_review_profile must be a profile ID or null."),
                    };
                    let partial = method == "PATCH";
                    let update_binding = !partial || payload.contains_key("auto_review_profile");
                    let update = |binding| {
                        board
                            .update_project_configuration_and_policy(
                                project_id,
                                mode,
                                |instructions, settings, fmt| {
                                    apply_project_settings(
                                        instructions,
                                        settings,
                                        fmt,
                                        payload,
                                        partial,
                                    )?;
                                    if update_binding {
                                        settings.auto_review_binding = binding;
                                    }
                                    Ok(())
                                },
                            )
                            .map_err(|error| error.to_string())
                    };
                    if let Some(id) = reviewer {
                        self.controller.agents.with_definition_bindings(|| {
                            let (_, _, binding) =
                                self.controller.auto_review_identity(project_id, &id)?;
                            update(Some(binding))
                        })
                    } else {
                        update(None)
                    }
                };
                let (instructions, settings, formatters) = match configuration {
                    Ok(configuration) => configuration,
                    Err(error) => return bad(&error),
                };
                let policy = match board.publication_mode(project_id) {
                    Ok(policy) => policy.key(),
                    Err(error) => return bad(&error.to_string()),
                };
                ok(json!({
                    "project_id": project_id,
                    "policy": policy,
                    "publish_policy": policy,
                    "enforced_by": "controller",
                    "instructions": instructions,
                    "offline": settings.offline,
                    "local_only": settings.local_only,
                    "plan_mode": settings.plan_mode,
                    "auto_triage": settings.auto_triage,
                    "auto_dispatch": settings.auto_dispatch,
                    "max_turns": settings.max_turns,
                    "max_minutes": settings.max_minutes,
                    "max_cost_usd": settings.max_cost_usd,
                    "auto_review_profile": settings.auto_review_profile,
                    "repo_map_budget": settings.repo_map_budget,
                    "verification_command": settings.verification_command,
                    "sandbox": settings.sandbox,
                    "transfers": settings.transfers,
                    "formatters": formatters,
                }))
            }
            GetCardsCardWorkspace => {
                let card_id = &parts[2];
                ok(json!({
                    "card_id": card_id,
                    "file_owner": Value::Null,
                    "mode": "shared_tree"
                }))
            }
            GetCardsCardChildren => {
                let card_id = &parts[2];
                match self.controller.board.assigned_children(card_id) {
                    Ok(rows) => ok(json!(rows.iter().map(|row| row.view()).collect::<Vec<_>>())),
                    Err(crate::board::BoardError::NotFound(_)) => not_found("card not found"),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardChildren => {
                let card_id = &parts[2];
                let request = match serde_json::from_str(body) {
                    Ok(request) => request,
                    Err(err) => return bad(&err.to_string()),
                };
                match crate::delegation::split(&self.controller, card_id, None, None, None, request)
                {
                    Ok(rows) => (201, json!(rows).to_string()),
                    Err(err) => bad(&err),
                }
            }
            GetCardsCardBudget => {
                let card_id = &parts[2];
                match self.controller.budgets.status(card_id) {
                    Ok(status) => ok(json!({"card_id": card_id, "status": format!("{status:?}")})),
                    Err(_) => ok(json!({"card_id": card_id, "status": "unavailable"})),
                }
            }
            GetProjectsIdSpending => {
                let id = &parts[2];
                if let Err(err) = self.controller.board.project(id) {
                    return not_found(&err.to_string());
                }
                let result = if method == "PUT" {
                    serde_json::from_str(body)
                        .map_err(|e| e.to_string())
                        .and_then(|limits| {
                            crate::spending::save_project(&self.controller, id, &limits)
                        })
                } else {
                    crate::spending::project_view(&self.controller, id)
                };
                result.map_or_else(|err| bad(&err), ok)
            }
            GetProjectsIdSpendingCards => {
                let id = &parts[2];
                if let Err(err) = self.controller.board.project(id) {
                    return not_found(&err.to_string());
                }
                crate::spending::board_view(&self.controller, id).map_or_else(|err| bad(&err), ok)
            }
            GetProjectsIdSpendingChat => {
                let id = &parts[2];
                if let Err(err) = self.controller.board.project(id) {
                    return not_found(&err.to_string());
                }
                crate::spending::session_view(&self.controller, id, &format!("chat:{id}"))
                    .map_or_else(|err| bad(&err), ok)
            }
            GetSessionsIdSpending => {
                let id = &parts[2];
                let project = match self.controller.sessions.get(id) {
                    Ok(Some(session)) => session.project,
                    Ok(None) => return not_found("session not found"),
                    Err(err) => return bad(&err.to_string()),
                };
                crate::spending::session_view(&self.controller, &project, id)
                    .map_or_else(|err| bad(&err), ok)
            }
            GetCardsIdSpending => {
                let id = &parts[2];
                let card = match self.controller.board.card(id) {
                    Ok(card) => card,
                    Err(err) => return not_found(&err.to_string()),
                };
                let result = if method == "PUT" {
                    serde_json::from_str(body)
                        .map_err(|e| e.to_string())
                        .and_then(|limits| {
                            crate::spending::save_card(&self.controller, &card, &limits)
                        })
                } else {
                    crate::spending::card_view(&self.controller, &card)
                };
                result.map_or_else(|err| bad(&err), ok)
            }
            PostCardsIdSpendingResume => {
                let id = &parts[2];
                match self.controller.board.resume_spending(id, true) {
                    Ok(true) => ok(json!({"resumed":true})),
                    Ok(false) => bad("This card is not paused by a spending limit."),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCardPatch => {
                let card_id = &parts[2];
                match self.controller.journal.recover(card_id) {
                    Ok(state) => ok(json!(state.patch)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetChecksCard => {
                let card_id = &parts[2];
                // A missing check is never reported as passed: absent rows
                // produce an empty list, not a synthetic pass.
                match self.controller.journal.recover(card_id) {
                    Ok(state) => ok(json!(state.checks)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetAgents => {
                let catalog = &self.controller.agents;
                let agents = match query_param_text(path, "project") {
                    Some(project) => catalog.list_for_project(&project),
                    None => catalog.list(),
                };
                match agents {
                    Ok(agents) => ok(json!({"agents": agents, "global": catalog.global().ok()})),
                    Err(err) => bad(&err),
                }
            }
            PatchAgentsPhaseModels => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Settings {
                    name: String,
                    scope: crate::agents::AgentScope,
                    planner_model: Option<crate::model_routing::PhaseTarget>,
                    editor_model: Option<crate::model_routing::PhaseTarget>,
                }
                let settings: Settings = match serde_json::from_str(body) {
                    Ok(settings) => settings,
                    Err(err) => return bad(&err.to_string()),
                };
                let project = match &settings.scope {
                    crate::agents::AgentScope::Global => None,
                    crate::agents::AgentScope::Project(id) => Some(id.as_str()),
                };
                if let Err(err) = self.controller.validate_phase_targets(
                    project,
                    settings.planner_model.iter().chain(&settings.editor_model),
                ) {
                    return bad(&err);
                }
                match self.controller.agents.set_phase_models(
                    &settings.name,
                    &settings.scope,
                    settings.planner_model,
                    settings.editor_model,
                ) {
                    Ok(Some(agent)) => ok(json!(agent)),
                    Ok(None) => not_found("agent profile not found in this scope"),
                    Err(err) => bad(&err),
                }
            }
            PostAgents => {
                let definition: crate::agents::AgentDefinition = match serde_json::from_str(body) {
                    Ok(definition) => definition,
                    Err(err) => return bad(&err.to_string()),
                };
                if let Err(err) = self.controller.validate_agent_phase_targets(&definition) {
                    return bad(&err);
                }
                match self.controller.agents.upsert(&definition) {
                    Ok(()) => (201, serde_json::to_string(&definition).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            GetAgentsGlobal => match self.controller.agents.global() {
                Ok(global) => ok(orchestrator_response(global)),
                Err(err) => bad(&err),
            },
            PutAgentsGlobal => {
                let definition: crate::agents::AgentDefinition = match serde_json::from_str(body) {
                    Ok(definition) => definition,
                    Err(err) => return bad(&err.to_string()),
                };
                if let Err(err) = self.controller.validate_agent_phase_targets(&definition) {
                    return bad(&err);
                }
                match self.controller.agents.set_global(&definition) {
                    Ok(()) => ok(json!(definition)),
                    Err(err) => bad(&err),
                }
            }
            PostAgentsGlobalReset => match self.controller.agents.reset_global() {
                Ok(()) => ok(orchestrator_response(
                    crate::agents::AgentRegistry::built_in_orchestrator(),
                )),
                Err(err) => bad(&err),
            },
            GetStats => {
                match crate::stats::report(&self.controller, |key| query_param_text(path, key)) {
                    Ok(report) => ok(report),
                    Err(err) => bad(&err),
                }
            }
            GetPricing => {
                let mut status = json!(self.controller.pricing.status());
                match self.controller.pricing.overrides() {
                    Ok(overrides) => {
                        status["overrides"] = json!(overrides);
                        ok(status)
                    }
                    Err(err) => bad(&err),
                }
            }
            GetPricingLookup => {
                let Some((provider, model)) = pricing_keys(path) else {
                    return bad("provider and model are required");
                };
                let config = match self.controller.providers.get(&provider) {
                    Ok(config) => config,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.pricing.overrides() {
                    Ok(overrides) => ok(json!(self.controller.pricing.lookup(
                        &overrides,
                        &provider,
                        config.as_ref(),
                        &model,
                    ))),
                    Err(err) => bad(&err),
                }
            }
            PutPricingOverrides => {
                let price: crate::pricing::PriceOverride = match serde_json::from_str(body) {
                    Ok(price) => price,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.pricing.set_override(&price) {
                    Ok(()) => ok(json!(price)),
                    Err(err) => bad(&err),
                }
            }
            DeletePricingOverrides => {
                let Some((provider, model)) = pricing_keys(path) else {
                    return bad("provider and model are required");
                };
                match self.controller.pricing.delete_override(&provider, &model) {
                    Ok(deleted) => ok(json!({"deleted": deleted})),
                    Err(err) => bad(&err),
                }
            }
            PostPricingRefresh => match self.controller.pricing.refresh() {
                Ok(started) => (202, json!({"queued": started}).to_string()),
                Err(err) => bad(&err),
            },
            GetUsage => {
                use crate::usage::UsageSelection;
                let session = query_param(path, "session");
                let agent = query_param(path, "agent");
                let selection = if let Some(id) = session.as_deref() {
                    UsageSelection::Session(id)
                } else if let Some(id) = agent.as_deref() {
                    UsageSelection::Agent(id)
                } else {
                    UsageSelection::All
                };
                let providers = match self.controller.providers.list() {
                    Ok(providers) => providers,
                    Err(err) => return bad(&err.to_string()),
                };
                let comparison = self.controller.pricing.codex_comparison(&providers);
                match self
                    .controller
                    .usage
                    .summary_selected(selection, comparison.as_ref())
                {
                    Ok((summary, api_equivalent_cost)) => {
                        let mut summary = json!(summary);
                        summary["api_equivalent_cost"] = json!(api_equivalent_cost);
                        ok(summary)
                    }
                    Err(err) => bad(&err),
                }
            }
            GetUsageExport => match self.controller.usage.export_json() {
                Ok(export) => ok(
                    json!({"records": serde_json::from_str::<Value>(&export).unwrap_or(Value::Null)}),
                ),
                Err(err) => bad(&err),
            },
            GetTraces => match self.controller.traces.list() {
                Ok(traces) => ok(json!(traces)),
                Err(err) => bad(&err),
            },
            GetTracesTraceId => {
                let trace_id = &parts[2];
                match self.controller.traces.get(trace_id) {
                    Ok(Some(trace)) => ok(json!(trace)),
                    Ok(None) => not_found(trace_id),
                    Err(err) => bad(&err),
                }
            }
            GetTracesTraceIdExportJsonl => {
                let trace_id = &parts[2];
                let format = &parts[4];
                let exported = match *format {
                    "jsonl" => self.controller.traces.export_jsonl(trace_id),
                    "markdown" | "md" => self.controller.traces.export_markdown(trace_id),
                    _ => return bad("unsupported trace export format"),
                };
                match exported {
                    Ok(text) => (200, text),
                    Err(err) => bad(&err),
                }
            }
            PostSessions => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let agent = payload["agent"].as_str().unwrap_or("worker");
                let project = payload["project"].as_str().unwrap_or("");
                let goal = payload["goal"].as_str().unwrap_or("");
                let created = if let Some(id) = payload["profile_id"].as_str() {
                    self.controller
                        .active_profile(project, id)
                        .and_then(|profile| {
                            let agent = self.controller.profile_agent(&profile)?;
                            self.controller
                                .sessions
                                .create_profile(&agent.name, project, goal, id)
                                .map_err(|e| e.to_string())
                        })
                } else {
                    self.controller
                        .sessions
                        .create(agent, project, goal)
                        .map_err(|e| e.to_string())
                };
                match created {
                    Ok(session) => (201, serde_json::to_string(&session).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetSessions => {
                let project = query_param(path, "project");
                match self.controller.sessions.list(project.as_deref()) {
                    Ok(sessions) => ok(json!(sessions)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetSessionsSearch => {
                let project = query_param(path, "project").unwrap_or_default();
                let needle = query_param_text(path, "q")
                    .or_else(|| query_param_text(path, "needle"))
                    .unwrap_or_default();
                match self.controller.sessions.search(&project, &needle) {
                    Ok(sessions) => ok(json!(sessions)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetSessionsSession => {
                let session_id = &parts[2];
                match self.controller.sessions.get(session_id) {
                    Ok(Some(session)) => ok(json!(session)),
                    Ok(None) => not_found(session_id),
                    Err(err) => bad(&err.to_string()),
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
            GetSessionsSessionTranscript => {
                let session_id = &parts[2];
                match self.controller.sessions.transcript(session_id) {
                    Ok(mut entries) => {
                        self.transcript_approval_states(session_id, &mut entries);
                        ok(json!(entries))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostSessionsSessionInject => {
                let session_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let kind = match payload["kind"].as_str().unwrap_or("steer") {
                    "stop" => crate::sessions::InjectionKind::Stop,
                    "queue" => crate::sessions::InjectionKind::Queue,
                    "steer" => crate::sessions::InjectionKind::Steer,
                    _ => return bad("kind must be steer, queue or stop"),
                };
                let text = payload["text"].as_str().unwrap_or("").trim();
                if kind != crate::sessions::InjectionKind::Stop && text.is_empty() {
                    return bad("a message is required");
                }
                match self.controller.sessions.inject(session_id, kind, text) {
                    Ok(mut injection) if kind == crate::sessions::InjectionKind::Stop => {
                        if let Err(err) = self.controller.sessions.stop_with_injection(
                            session_id,
                            None,
                            Some(&injection),
                        ) {
                            return bad(&err.to_string());
                        }
                        injection.state = crate::sessions::InjectionState::Delivered;
                        injection.delivered_at = Some(chrono::Utc::now());
                        (201, serde_json::to_string(&injection).unwrap_or_default())
                    }
                    Ok(injection) => (201, serde_json::to_string(&injection).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PatchSessionsSessionInjectionsId => {
                let session_id = &parts[2];
                let id = &parts[4];
                let (mut text, mut before) = (None, None);
                let payload;
                if method == "PATCH" {
                    payload = match serde_json::from_str::<Value>(body) {
                        Ok(value) => value,
                        Err(err) => return bad(&err.to_string()),
                    };
                    if let Some(value) = payload.get("text") {
                        text = match value
                            .as_str()
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                        {
                            Some(value) => Some(value),
                            None => return bad("a message is required"),
                        };
                    }
                    if let Some(value) = payload.get("before_id") {
                        before = if value.is_null() {
                            Some(None)
                        } else if let Some(value) = value.as_str() {
                            Some(Some(value))
                        } else {
                            return bad("before_id must be an injection ID or null");
                        };
                    }
                    if text.is_none() && before.is_none() {
                        return bad("text or before_id is required");
                    }
                }
                match self.controller.sessions.update_queue(
                    session_id,
                    id,
                    text,
                    before,
                    method == "DELETE",
                ) {
                    Ok(()) => ok(json!({"id":id})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostSessionsSessionStop => {
                let session_id = &parts[2];
                let project = if body.trim().is_empty() {
                    None
                } else {
                    match serde_json::from_str::<Value>(body) {
                        Ok(value) if value.get("project_id").is_none() => None,
                        Ok(value) => match value["project_id"].as_str().filter(|id| !id.is_empty())
                        {
                            Some(id) => Some(id.to_string()),
                            None => return bad("project_id must be a non-empty string"),
                        },
                        Err(err) => return bad(&err.to_string()),
                    }
                };
                match self
                    .controller
                    .sessions
                    .stop(session_id, project.as_deref())
                {
                    Ok(()) => ok(json!({"session_id": session_id, "status": "stopped"})),
                    Err(crate::sessions::SessionError::NotFound(_)) => not_found(session_id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostMessagesBroadcast => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let sender = payload["sender"].as_str().unwrap_or("operator");
                let channel = payload["channel"].as_str().unwrap_or("broadcast");
                let message = payload["body"].as_str().unwrap_or("");
                let project = payload["project"].as_str().unwrap_or("");
                let recipients: Vec<&str> = payload["recipients"]
                    .as_array()
                    .map(|values| values.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                match self.controller.messaging.broadcast(
                    sender,
                    project,
                    channel,
                    message,
                    &recipients,
                ) {
                    Ok(receipts) => ok(json!(receipts)),
                    Err(err) => bad(&err),
                }
            }
            GetTransfersStats => match self.controller.messaging.transfer_stats() {
                Ok(stats) => ok(json!(stats)),
                Err(err) => bad(&err),
            },
            GetMessages => self.list_messages(path, false),
            GetMessagesThreads => self.list_messages(path, true),
            GetRuns => match self.controller.lifecycle.list() {
                Ok(runs) => ok(json!(runs)),
                Err(err) => bad(&err.to_string()),
            },
            GetSessionsSessionInjections => {
                let session_id = &parts[2];
                match self.controller.sessions.injections(session_id) {
                    Ok(injections) => ok(json!(injections)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetRunsRunId => {
                let run_id = &parts[2];
                match self.controller.lifecycle.get(run_id) {
                    Ok(Some(run)) => ok(json!(run)),
                    Ok(None) => not_found(run_id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostRunsRunIdHeartbeat => {
                let run_id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let note = payload["note"].as_str().unwrap_or("operator heartbeat");
                match self.controller.heartbeat(run_id, note) {
                    Ok(()) => ok(json!({"run_id": run_id, "status": "active"})),
                    Err(err) => bad(&err),
                }
            }
            PostRunsRunIdTerminal => {
                let run_id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let kind = match payload["kind"].as_str().unwrap_or("completed") {
                    "review" => crate::lifecycle::TerminalKind::Review,
                    "blocked" => crate::lifecycle::TerminalKind::Blocked,
                    _ => crate::lifecycle::TerminalKind::Completed,
                };
                match self.controller.terminal(run_id, kind) {
                    Ok(()) => ok(json!({"run_id": run_id, "terminal": format!("{kind:?}")})),
                    Err(err) => bad(&err),
                }
            }
            PostRunsReclaim => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let seconds = payload["timeout_secs"].as_i64().unwrap_or(60) as i64;
                let limit = payload["failure_limit"].as_u64().unwrap_or(2) as u32;
                match self
                    .controller
                    .reclaim_stale(chrono::Duration::seconds(seconds), limit)
                {
                    Ok(result) => ok(json!(result)),
                    Err(err) => bad(&err),
                }
            }
            GetEffectsKey => {
                let key = &parts[2];
                match self.controller.effects.get(key) {
                    Ok(Some(record)) => ok(json!(record)),
                    Ok(None) => not_found(key),
                    Err(err) => bad(&err),
                }
            }
            PostCardsTriage => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let project = payload["project_id"].as_str().unwrap_or("");
                let title = payload["title"].as_str().unwrap_or("");
                let body_text = payload["body"].as_str().unwrap_or("");
                let priority = payload["priority"].as_i64().unwrap_or(0) as i32;
                match self
                    .controller
                    .board
                    .create_triage_card(project, title, body_text, priority)
                {
                    Ok(card) => (201, self.card_payload(&card).to_string()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardSpecify => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.board.specify_card(
                    card_id,
                    payload["goal"].as_str().unwrap_or(""),
                    payload["approach"].as_str().unwrap_or(""),
                    payload["acceptance"].as_str().unwrap_or(""),
                ) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardBlock => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let kind = match payload["kind"].as_str().unwrap_or("needs_input") {
                    "dependency" => crate::board::BlockKind::Dependency,
                    "capability" => crate::board::BlockKind::Capability,
                    "transient" => crate::board::BlockKind::Transient,
                    _ => crate::board::BlockKind::NeedsInput,
                };
                match self.controller.block_card(
                    card_id,
                    kind,
                    payload["reason"].as_str().unwrap_or(""),
                ) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardUnblock => {
                let card_id = &parts[2];
                match self.controller.board.unblock_card(card_id) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardChanges => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.board.request_changes(
                    card_id,
                    payload["reviewer"].as_str().unwrap_or(""),
                    payload["rationale"].as_str().unwrap_or(""),
                ) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardReopenReview => {
                let card_id = &parts[2];
                match self.controller.board.reopen_review(card_id) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardArchive => {
                let card_id = &parts[2];
                match self.controller.archive_card(card_id) {
                    Ok(card) => {
                        if let Err(err) = self.controller.queue.remove_target("card", card_id) {
                            return bad(&err);
                        }
                        ok(self.card_payload(&card))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardComplete => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let metadata = payload["metadata"].to_string();
                match self.controller.board.complete_card(
                    card_id,
                    payload["summary"].as_str().unwrap_or(""),
                    &metadata,
                ) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardContract => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let checks: Vec<&str> = payload["checks"]
                    .as_array()
                    .map(|values| values.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                match self
                    .controller
                    .board
                    .set_completion_contract(card_id, &checks)
                {
                    Ok(()) => ok(json!({"card_id": card_id, "checks": checks})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardLink => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .board
                    .link(card_id, payload["child_id"].as_str().unwrap_or(""))
                {
                    Ok(()) => ok(json!({"parent": card_id})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardUnlink => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .board
                    .unlink(card_id, payload["child_id"].as_str().unwrap_or(""))
                {
                    Ok(()) => ok(json!({"parent": card_id})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCardExecution => {
                let card_id = &parts[2];
                match self.controller.overrides.get(card_id) {
                    Ok(Some(override_)) => ok(json!(override_)),
                    Ok(None) => ok(json!({"card_id": card_id, "revision": 0})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutCardsCardExecution => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let plan_mode =
                    match serde_json::from_value::<Option<bool>>(payload["plan_mode"].clone()) {
                        Ok(mode) => mode,
                        Err(_) => return bad("plan_mode must be true, false or null"),
                    };
                let previous = match self.controller.overrides.get(card_id) {
                    Ok(row) => row,
                    Err(err) => return bad(&err.to_string()),
                };
                let target = |key: &str, saved| match payload.get(key) {
                    Some(value) => serde_json::from_value::<
                        Option<crate::model_routing::PhaseTarget>,
                    >(value.clone()),
                    None => Ok(saved),
                };
                let planner_model = match target(
                    "planner_model",
                    previous.as_ref().and_then(|row| row.planner_model.clone()),
                ) {
                    Ok(model) => model,
                    Err(err) => return bad(&err.to_string()),
                };
                let editor_model = match target(
                    "editor_model",
                    previous.as_ref().and_then(|row| row.editor_model.clone()),
                ) {
                    Ok(model) => model,
                    Err(err) => return bad(&err.to_string()),
                };
                if payload.get("planner_model").is_some() || payload.get("editor_model").is_some() {
                    let card = match self.controller.board.card(card_id) {
                        Ok(card) => card,
                        Err(err) => return bad(&err.to_string()),
                    };
                    if let Err(err) = self.controller.validate_phase_targets(
                        Some(&card.project_id),
                        payload
                            .get("planner_model")
                            .and(planner_model.as_ref())
                            .into_iter()
                            .chain(payload.get("editor_model").and(editor_model.as_ref())),
                    ) {
                        return bad(&err);
                    }
                }
                let override_ = crate::overrides::ExecutionOverride {
                    card_id: card_id.to_string(),
                    model: payload["model"].as_str().map(str::to_string),
                    provider: payload["provider"].as_str().map(str::to_string),
                    skills: payload["skills"]
                        .as_array()
                        .map(|values| {
                            values
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    tool_allow: payload["tool_allow"].as_array().map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    }),
                    credential_scope: payload["credential_scope"].as_str().map(str::to_string),
                    worktree: payload["worktree"].as_bool().unwrap_or(false),
                    auto_run: payload["auto_run"].as_bool().unwrap_or(false),
                    plan_mode,
                    planner_model,
                    editor_model,
                    auto_max_attempts: payload["auto_max_attempts"].as_u64().unwrap_or(3) as u32,
                    max_turns: payload["max_turns"].as_u64().map(|turns| turns as u32),
                    base_branch: payload["base_branch"].as_str().map(str::to_string),
                    revision: 0,
                };
                let expected = payload["revision"].as_u64().unwrap_or(0);
                let agent = self.controller.agents.global().unwrap_or_else(|_| {
                    crate::agents::AgentDefinition {
                        name: "worker".to_string(),
                        soul_md: String::new(),
                        system_prompt: String::new(),
                        model: String::new(),
                        planner_model: None,
                        editor_model: None,
                        tool_allow: Vec::new(),
                        scope: crate::agents::AgentScope::Global,
                    }
                });
                match self.controller.overrides.set(&override_, expected, &agent) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetInteractions => {
                use crate::interactions::{Filter, State};
                let state = match query_param(path, "state").as_deref() {
                    None | Some("pending") => Some(State::Pending),
                    Some("all") => None,
                    _ => return bad("state must be pending or all"),
                };
                match self.controller.interactions.list(Filter {
                    project: query_param_text(path, "project").as_deref(),
                    card: query_param_text(path, "card").as_deref(),
                    session: query_param_text(path, "session").as_deref(),
                    state,
                }) {
                    Ok(items) => ok(json!(items)),
                    Err(error) => bad(&error),
                }
            }
            GetInteractionsId => {
                let id = &parts[2];
                match self.controller.interactions.get(id) {
                    Ok(Some(item)) => ok(json!(item)),
                    Ok(None) => not_found("interaction not found"),
                    Err(error) => bad(&error),
                }
            }
            PostInteractionsIdAnswer => {
                let id = &parts[2];
                let action = &parts[3];
                let store = &self.controller.interactions;
                let result = match *action {
                    "decline" => store.decline(id),
                    "answer" => {
                        let payload: Value = parse_json(body);
                        let Some(answer) = payload.get("answer") else {
                            return bad("answer is required");
                        };
                        let summary = match payload.get("summary") {
                            None | Some(Value::Null) => None,
                            Some(Value::String(summary)) => Some(summary.as_str()),
                            _ => return bad("summary must be text"),
                        };
                        store.answer(id, answer.clone(), summary)
                    }
                    "secret" => {
                        let payload = parse_json(body);
                        let Some(value) = payload["value"].as_str() else {
                            return bad("secret value is required");
                        };
                        store.secret(id, value, &self.controller.secrets)
                    }
                    _ => unreachable!(),
                };
                match result {
                    Ok(item) => match self.controller.resume_interaction(&item) {
                        Ok(()) => ok(json!(item)),
                        Err(error) => bad(&error),
                    },
                    Err(error) if error == "interaction not found" => not_found(&error),
                    Err(error) if error == "interaction is not pending" => {
                        (409, json!({"error": error}).to_string())
                    }
                    Err(error) => bad(&error),
                }
            }
            GetNotifications => {
                let unread_only = query_param(path, "unread")
                    .map(|value| value == "1" || value == "true")
                    .unwrap_or(false);
                match self.controller.notifications.list(unread_only) {
                    Ok(notices) => ok(json!(notices)),
                    Err(err) => bad(&err),
                }
            }
            PostNotificationsIdRead => {
                let id = &parts[2];
                match self.controller.notifications.mark_read(id) {
                    Ok(()) => ok(json!({"id": id, "read": true})),
                    Err(err) => bad(&err),
                }
            }
            PostSessionsSessionReconcile => {
                let session_id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                // An unrecognized status is refused, not silently completed:
                // reconciliation is an explicit operator decision.
                let status = match payload["status"].as_str() {
                    Some("failed") => crate::sessions::SessionStatus::Failed,
                    Some("stopped") => crate::sessions::SessionStatus::Stopped,
                    Some("completed") => crate::sessions::SessionStatus::Completed,
                    _ => return bad("reconciliation must be completed, failed or stopped"),
                };
                match self.controller.sessions.reconcile(session_id, status) {
                    Ok(()) => {
                        ok(json!({"session_id": session_id, "status": format!("{status:?}")}))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetKnowledgeNotes => {
                let project = query_param(path, "project").unwrap_or_default();
                match self.controller.knowledge.notes(&project) {
                    Ok(notes) => ok(json!(notes)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgeNotes => {
                let note: crate::knowledge::Note = match serde_json::from_str(body) {
                    Ok(note) => note,
                    Err(err) => return bad(&err.to_string()),
                };
                let expected = query_param(path, "expected").unwrap_or_default();
                let expected = if expected.is_empty() {
                    None
                } else {
                    Some(expected.as_str())
                };
                match self.controller.knowledge.upsert_note(&note, expected) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgeTodos => {
                let project = query_param(path, "project").unwrap_or_default();
                let plan = query_param(path, "plan");
                match self.controller.knowledge.todos(&project, plan.as_deref()) {
                    Ok(todos) => ok(json!(todos)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgeTodos => {
                let todo: crate::knowledge::Todo = match serde_json::from_str(body) {
                    Ok(todo) => todo,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.knowledge.upsert_todo(&todo) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgePlans => {
                let project = query_param(path, "project").unwrap_or_default();
                match self.controller.knowledge.plans(&project) {
                    Ok(plans) => ok(json!(plans)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgePlans => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let project = payload["project_id"].as_str().unwrap_or("");
                let title = payload["title"].as_str().unwrap_or("");
                let markdown = payload["markdown"].as_str().unwrap_or("");
                match self
                    .controller
                    .knowledge
                    .create_plan(project, title, markdown)
                {
                    Ok(plan) => (201, serde_json::to_string(&plan).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgePlansPlanIdReview => {
                use crate::knowledge::PlanStatus;

                let plan_id = &parts[3];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let status = match payload["status"].as_str().unwrap_or("proposed") {
                    "changes_requested" => PlanStatus::ChangesRequested,
                    "approved" => PlanStatus::Approved,
                    "in_progress" => PlanStatus::InProgress,
                    "verified" => PlanStatus::Verified,
                    _ => PlanStatus::Proposed,
                };
                // Only decisions have a reviewer. Ignore any client-supplied name.
                let reviewer = match status {
                    PlanStatus::ChangesRequested | PlanStatus::Approved => {
                        if self.auth_required() {
                            match token
                                .map(|token| self.controller.auth.session(token))
                                .transpose()
                            {
                                Ok(Some(Some(principal))) => Some(principal.name),
                                Ok(_) => {
                                    return (401, json!({"error":"sign in required"}).to_string())
                                }
                                Err(err) => return (500, json!({"error":err}).to_string()),
                            }
                        } else {
                            Some("operator".into())
                        }
                    }
                    _ => None,
                };
                let revision = payload["revision"].as_str();
                let rationale = payload["rationale"].as_str();
                match self.controller.knowledge.set_plan_status(
                    plan_id,
                    status,
                    reviewer.as_deref(),
                    revision,
                    rationale,
                ) {
                    Ok(plan) => ok(json!(plan)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgePlansPlanIdEdit => {
                let plan_id = &parts[3];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let markdown = payload["markdown"].as_str().unwrap_or("");
                let expected = payload["revision"].as_str().unwrap_or("");
                match self
                    .controller
                    .knowledge
                    .set_plan_markdown(plan_id, markdown, expected)
                {
                    Ok(plan) => ok(json!(plan)),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgeArtifacts => {
                let project = query_param(path, "project").unwrap_or_default();
                let owner_kind = query_param(path, "kind").unwrap_or_default();
                let owner_id = query_param(path, "owner").unwrap_or_default();
                match self
                    .controller
                    .knowledge
                    .artifacts(&project, &owner_kind, &owner_id)
                {
                    Ok(artifacts) => ok(json!(artifacts)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgeArtifacts => {
                let artifact: crate::knowledge::Artifact = match serde_json::from_str(body) {
                    Ok(artifact) => artifact,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.knowledge.upsert_artifact(&artifact) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgePin => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let session = payload["session_id"].as_str().unwrap_or("");
                let kind = payload["kind"].as_str().unwrap_or("");
                let id = payload["id"].as_str().unwrap_or("");
                match self.controller.knowledge.pin(session, kind, id) {
                    Ok(()) => ok(json!({"session_id": session, "kind": kind, "id": id})),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgePinned => {
                let session = query_param(path, "session").unwrap_or_default();
                match self.controller.knowledge.pinned(&session) {
                    Ok(pinned) => ok(json!(pinned)),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgeSearch => {
                let project = query_param(path, "project").unwrap_or_default();
                let needle = query_param(path, "q").unwrap_or_default();
                match self.controller.knowledge.search(&project, &needle) {
                    Ok(found) => ok(found),
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardReady => {
                let card_id = &parts[2];
                let action = &parts[3];
                self.card_action(card_id, action)
            }
            GetCommandsCatalog => {
                if query_param(path, "project").is_some() {
                    return self.dispatch_json(Inner::GetCommands, call);
                }
                ok(json!(crate::slash_commands::catalog()))
            }
            GetCommands => {
                let project = query_param_text(path, "project");
                match crate::custom_commands::list(&self.controller, project.as_deref()) {
                    Ok(commands) if parts.len() == 2 => ok(json!(commands)),
                    Ok(commands) => {
                        let name = percent_decode(parts[2]);
                        let name = name.strip_prefix('/').unwrap_or(&name);
                        match commands.iter().find(|entry| {
                            entry.source != crate::custom_commands::Source::Builtin
                                && entry.name.strip_prefix('/') == Some(name)
                        }) {
                            Some(command) => match command.body() {
                                Ok(body) => ok(json!({"name": command.name, "body": body})),
                                Err(err) => bad(&err),
                            },
                            None => not_found(name),
                        }
                    }
                    Err(err) => bad(&err),
                }
            }
            PostCommandsParse => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let input = payload["input"].as_str().unwrap_or("");
                let command = match crate::slash_commands::parse(input) {
                    Ok(command) => command,
                    Err(err) => return bad(&err),
                };
                let outcome = crate::slash_commands::evaluate(command, payload["goal"].as_str());
                ok(json!(outcome))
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
        let route = path.split('?').next().unwrap_or(path);
        let parts: Vec<_> = route.trim_matches('/').split('/').collect();
        if self.controller.on_phone() && phone_endpoint_forbidden(method, &parts) {
            return bad(crate::platform::PHONE_REFUSAL);
        }
        let entry = routes::find(method, route, &parts);
        if let Err(refusal) = self.authorize_route(entry, route, token) {
            return refusal;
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
        };
        match entry {
            Some(entry) => entry.dispatch(self, &call),
            None => not_found("not found"),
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
                    board.approve_review(
                        card,
                        decision.note.as_deref().unwrap_or_default(),
                        expected_attempt,
                        expected_policy,
                        actor,
                    )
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
        if !entry.is_some_and(|route| route.requires_sign_in) && !self.auth_required() {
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
            PostAuthLogout => {
                if let Some(token) = token {
                    let _ = auth.revoke(token);
                }
                ok(json!({"signed_out": true}))
            }
            PutAuthSettings => {
                let required = payload()["required"].as_bool().unwrap_or(false);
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
        // The first agent run shares this warmup. Health never waits for it.
        let warmup = self.controller.clone();
        std::thread::spawn(move || warmup.prepare_worker_sandbox());
        if let Some(address) = server.server_addr().to_ip() {
            self.controller.browser.set_controller_address(address);
        }
        if !self.controller.on_phone() {
            self.controller.start_messaging();
        }
        let sweeper = Arc::clone(self);
        let queue = Arc::clone(&self.controller);
        std::thread::spawn(move || loop {
            if !queue.on_phone() || queue.phone_runs.accepts() {
                if let Err(err) = queue.spawn_queued_workers() {
                    eprintln!("queue drain failed: {err}");
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
        let triage = Arc::clone(&self.controller);
        std::thread::spawn(move || loop {
            if triage.sweep_auto_triage().is_err() {
                eprintln!("Automatic triage could not process its queue.");
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
        });
        let work = Arc::clone(&self.controller);
        std::thread::spawn(move || loop {
            if work.sweep_auto_work().is_err() {
                eprintln!("Automatic project work could not process its queue.");
            }
            std::thread::sleep(std::time::Duration::from_secs(15));
        });
        let review = Arc::clone(&self.controller);
        std::thread::spawn(move || loop {
            if review.sweep_auto_review().is_err() {
                eprintln!("Automatic review could not process its queue.");
            }
            std::thread::sleep(std::time::Duration::from_secs(15));
        });
        let publisher = Arc::clone(&self.controller);
        if !self.controller.on_phone() {
            std::thread::spawn(move || loop {
                if let Err(err) = publisher.sweep_publications(chrono::Utc::now()) {
                    eprintln!("publish sweep failed: {err}");
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
            });
        }
        let feed = Arc::clone(&self.controller);
        std::thread::spawn(move || loop {
            if let Err(err) = feed.sweep_forge_feed(chrono::Utc::now()) {
                eprintln!("forge activity sweep failed: {err}");
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
        let upkeep = self.controller.clone();
        std::thread::spawn(move || loop {
            if let Err(err) = upkeep.sweep_user_upkeep() {
                eprintln!("operator upkeep failed: {err}");
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
        // Documentation cache jobs: recover dead workers, then run queued
        // fetch, refresh and index jobs. One job at a time, like the
        // schedule sweep.
        let docs = self.controller.clone();
        std::thread::spawn(move || loop {
            if let Err(err) = docs.sweep_docs_jobs() {
                eprintln!("docs job sweep failed: {err}");
            }
            std::thread::sleep(std::time::Duration::from_secs(15));
        });
        if self.controller.event_log.enabled() {
            let event_memory = self.controller.clone();
            std::thread::spawn(move || loop {
                if event_memory.sweep_event_memory().is_err() {
                    eprintln!("Event memory could not process an episode.");
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            });
        }
        std::thread::spawn(move || loop {
            let controller = &sweeper.controller;
            if controller.on_phone() && !controller.phone_runs.accepts() {
                std::thread::sleep(std::time::Duration::from_secs(1));
                continue;
            }
            if let Err(err) = controller.sweep_due_schedules() {
                eprintln!("schedule sweep failed: {err}");
            }
            // Automatic card runs opted in by execution overrides.
            if let Err(err) = controller.sweep_forge_waits(chrono::Utc::now()) {
                eprintln!("forge wait sweep failed: {err}");
            }
            if let Err(err) = controller.auto_sweep() {
                eprintln!("auto sweep failed: {err}");
            }
            // Keep 30 days of operational history; usage remains available
            // to the stats API until the operator explicitly prunes it.
            let _ = controller.prune_operational_history(30);
            if let Err(err) = controller.checkpoints.prune(chrono::Utc::now()) {
                eprintln!("checkpoint sweep failed: {err}");
            }
            if let Err(err) = controller.messaging.prune_transfers(chrono::Utc::now()) {
                eprintln!("transfer sweep failed: {err}");
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
        });
        for request in server.incoming_requests() {
            let api = Arc::clone(self);
            std::thread::spawn(move || api.respond(request));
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
        let token = request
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
                    if name.eq_ignore_ascii_case("entropy_session") {
                        Some(value.to_string())
                    } else {
                        None
                    }
                })
            })
            .filter(|token| !token.is_empty())
            .or_else(|| {
                // Scripts and the CLI send the token as a bearer header.
                request.headers().iter().find_map(|header| {
                    if !header
                        .field
                        .as_str()
                        .as_str()
                        .eq_ignore_ascii_case("authorization")
                    {
                        return None;
                    }
                    header
                        .value
                        .as_str()
                        .strip_prefix("Bearer ")
                        .map(|token| token.trim().to_string())
                })
            });
        let route = path.split('?').next().unwrap_or(&path).to_string();
        let parts: Vec<_> = route.split('/').skip(1).collect();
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
            let _ = request.as_reader().read_to_string(&mut body);
        }
        if let Some(Socket::RunStream) = lane {
            let card = parts[2];
            if let Err((status, text)) = self.authorize("GET", &route, token.as_deref()) {
                let _ = request.respond(json_response(status, text));
            } else if let Some(stream) = self.controller.card_streams.active(card) {
                respond_sse(request, |emit| stream.watch(emit));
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
        let (status, text) = self.handle_with_auth(&method, &path, &body, token.as_deref());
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
        if route == "/api/phone/git-credential"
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
        // The panel keeps its session in an HttpOnly cookie; the token in the
        // JSON body stays for CLI clients. SameSite=Strict blocks cross-site
        // requests from carrying it.
        if status == 200 && (route == "/api/auth/login" || route == "/api/auth/setup") {
            if let Some(token) = parse_json(&text)["token"].as_str() {
                let cookie = format!("entropy_session={token}; Path=/; HttpOnly; SameSite=Strict");
                if let Ok(header) = Header::from_bytes(&b"Set-Cookie"[..], cookie.as_bytes()) {
                    response = response.with_header(header);
                }
            }
        }
        if route == "/api/auth/logout" {
            let cookie = "entropy_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0";
            if let Ok(header) = Header::from_bytes(&b"Set-Cookie"[..], cookie.as_bytes()) {
                response = response.with_header(header);
            }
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
        ["api", "hosts" | "lsp" | "workstations" | "runbooks" | "mcp" | "screenshots" | "forge", ..]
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
            .entry("auto_dispatch")
            .or_insert_with(|| json!(settings.auto_dispatch));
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

fn parse_link_kind(value: &str) -> crate::memory_graph::LinkKind {
    serde_json::from_value(serde_json::Value::String(value.to_string()))
        .unwrap_or(crate::memory_graph::LinkKind::RelatesTo)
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

/// Branch and dirty state of a project checkout, read with
/// `git status -b --porcelain` (no shell, no hooks). `Err` when there is no
/// directory or Git cannot read it: the caller reports null, not a clean tree.
fn repo_state(directory: Option<&str>) -> Result<Value, String> {
    let directory = directory.ok_or_else(|| "no directory enrolled".to_string())?;
    let out = crate::execution::controller_git()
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
        .current_dir(directory)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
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
fn projects_summary(controller: &Controller) -> Result<Vec<Value>, String> {
    use crate::interactions::{Filter, State};
    use crate::sessions::SessionStatus;
    let projects = controller.board.projects().map_err(|e| e.to_string())?;
    // One read of the event log for every project: the newest event per card.
    let events = controller.board.all_events().map_err(|e| e.to_string());
    let mut latest_event: std::collections::HashMap<String, chrono::DateTime<chrono::Utc>> =
        std::collections::HashMap::new();
    if let Ok(events) = &events {
        for event in events {
            let slot = latest_event
                .entry(event.card_id.clone())
                .or_insert(event.at);
            if event.at > *slot {
                *slot = event.at;
            }
        }
    }
    let mut rows = Vec::with_capacity(projects.len());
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
                let latest = cards
                    .iter()
                    .filter_map(|c| latest_event.get(&c.id).copied())
                    .max();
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
        let (sessions_active, session_activity) = match controller.sessions.list(Some(&project.id))
        {
            Ok(list) => (
                json!(list
                    .iter()
                    .filter(|s| matches!(s.status, SessionStatus::Running | SessionStatus::Waiting))
                    .count()),
                list.iter().map(|s| s.updated_at).max(),
            ),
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
        let repo = match repo_state(project.directory.as_deref()) {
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
                            .recv_timeout(std::time::Duration::from_secs(10))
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
