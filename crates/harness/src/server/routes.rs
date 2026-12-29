//! One declaration per operation. The catalogue owns route matching; the
//! handler owns the operation and its business rules.

use super::{not_found, Api};
use crate::auth::Role;
use serde::Serialize;

#[derive(Clone, Copy)]
pub(super) enum RequestShape {
    None,
    Json(&'static str),
    JsonOrMultipart,
}

#[derive(Clone, Copy)]
pub(super) struct ResponseShape {
    pub status: &'static str,
    pub schema: &'static str,
}

pub(super) struct Call<'a> {
    pub parts: &'a [&'a str],
    pub method: &'a str,
    pub path: &'a str,
    pub body: &'a str,
    pub token: Option<&'a str>,
    /// The launch-scoped loopback proof a caller presented, when any. Only
    /// interactive routes consult it, and only while sign-in is off.
    pub proof: Option<&'a str>,
    /// What the HTTP layer observed about the peer and headers. The access
    /// probe answers truthfully only for a direct loopback transport.
    pub transport: Option<super::Transport>,
    /// The step-up cookie of a root approval, and the one to set.
    pub stepup: Option<&'a str>,
    pub issued: &'a std::cell::RefCell<Option<String>>,
    /// A password on this request did not cross the network unencrypted.
    pub private: bool,
}

pub(super) struct Route {
    pub method: &'static str,
    pub path: &'static str,
    pub access: Access,
    pub request: RequestShape,
    pub response: ResponseShape,
    pub socket: Option<Socket>,
    pub query: &'static [&'static str],
    pub requires_sign_in: bool,
    pub max_body_bytes: Option<usize>,
    native: Option<NativeControl>,
    /// Interactive host access (real PTY, full-text writes): a signed-in
    /// admin, or the launch-scoped proof while sign-in is off. Fail closed.
    pub interactive: bool,
    handler: fn(&Api, &Call<'_>) -> (u16, String),
}

#[derive(Clone, Copy)]
pub(super) enum Socket {
    Message,
    Transfer,
    RunStream,
    ChatStream,
    Attachment,
    Screenshot,
    PhonePatch,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Public(PublicPath),
    Role(Role),
    NativeLaunchCredential,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PublicPath {
    Exact,
    Redirect,
}

#[derive(Clone, Copy)]
pub(super) enum NativeControl {
    Status,
    Pause,
    Resume,
}

impl NativeControl {
    pub(super) fn desired_state(self) -> Option<bool> {
        match self {
            Self::Status => None,
            Self::Pause => Some(false),
            Self::Resume => Some(true),
        }
    }
}

impl Route {
    pub(super) fn is_public(&self) -> bool {
        matches!(self.access, Access::Public(_))
    }

    pub(super) fn allows_anonymous(&self, path: &str) -> bool {
        match self.access {
            Access::Public(PublicPath::Exact) => path == self.path,
            Access::Public(PublicPath::Redirect) => true,
            _ => false,
        }
    }

    pub(super) fn required_role(&self) -> Option<Role> {
        match self.access {
            Access::Role(role) => Some(role),
            Access::Public(_) => Some(Role::Viewer),
            Access::NativeLaunchCredential => None,
        }
    }

    const fn query(mut self, names: &'static [&'static str]) -> Self {
        self.query = names;
        self
    }

    pub(super) fn dispatch(&self, api: &Api, call: &Call<'_>) -> (u16, String) {
        (self.handler)(api, call)
    }

    pub fn matches(&self, method: &str, parts: &[&str]) -> bool {
        self.method == method && {
            let mut parts = parts.iter();
            self.path
                .strip_prefix('/')
                .unwrap()
                .split('/')
                .all(|pattern| {
                    parts
                        .next()
                        .is_some_and(|part| pattern.starts_with('{') || pattern == *part)
                })
                && parts.next().is_none()
        }
    }
}

use RequestShape::{Json, None as NoBody};
use Role::{Admin, Operator, Viewer};

macro_rules! request_shape {
    ("GET") => {
        NoBody
    };
    ("DELETE") => {
        NoBody
    };
    ($method:tt) => {
        Json("*")
    };
}

// An omitted access policy is not a valid catalogue entry.
macro_rules! route_access {
    (Public) => {
        Access::Public(PublicPath::Exact)
    };
    (PublicRedirect) => {
        Access::Public(PublicPath::Redirect)
    };
    (NativeLaunchCredential) => {
        Access::NativeLaunchCredential
    };
    ($role:ident) => {
        Access::Role($role)
    };
}

macro_rules! route {
    ($method:tt, $path:literal, $role:ident, $handler:expr) => {
        route!(
            $method,
            $path,
            $role,
            request_shape!($method),
            "2XX",
            "",
            $handler
        )
    };
    ($method:literal, $path:literal, $role:ident, $input:expr, $status:literal, $output:literal, $handler:expr) => {
        Route {
            method: $method,
            path: $path,
            access: route_access!($role),
            request: $input,
            response: ResponseShape {
                status: $status,
                schema: $output,
            },
            socket: Option::None,
            query: &[],
            requires_sign_in: false,
            max_body_bytes: None,
            native: None,
            interactive: false,
            handler: $handler,
        }
    };
}

// Optional request metadata stays beside each route declaration.
macro_rules! metadata {
    ($route:expr) => { $route };
    ($route:expr; signed_in $($rest:tt)*) => {
        metadata!(Route { requires_sign_in: true, ..$route } $($rest)*)
    };
    ($route:expr; interactive $($rest:tt)*) => {
        metadata!(Route { interactive: true, ..$route } $($rest)*)
    };
    ($route:expr; max_body_bytes [$limit:expr] $($rest:tt)*) => {
        metadata!(Route { max_body_bytes: Some($limit), ..$route } $($rest)*)
    };
    ($route:expr; query [$($name:literal),*] $($rest:tt)*) => {
        metadata!($route.query(&[$($name),*]) $($rest)*)
    };
}

macro_rules! json_route {
    ($handler:expr; $method:tt, $path:literal, $role:ident $(; $($meta:tt)*)?) => {
        metadata!(route!($method, $path, $role, $handler) $(; $($meta)*)?)
    };
    ($handler:expr; $method:tt, $path:literal, $role:ident, $request:expr, $status:literal, $output:literal $(; $($meta:tt)*)?) => {
        metadata!(route!($method, $path, $role, $request, $status, $output, $handler) $(; $($meta)*)?)
    };
}

macro_rules! socket {
    ($lane:ident, $($route:tt)*) => {
        Route { socket: Some(Socket::$lane), ..route!($($route)*) }
    };
}

static SOCKET_ROUTES: &[Route] = &[
    socket!(
        Message,
        "POST",
        "/api/messages",
        Operator,
        RequestShape::JsonOrMultipart,
        "2XX",
        "",
        |api, call| api.send_json_message(call.body, call.token)
    ),
    socket!(
        Transfer,
        "GET",
        "/api/transfers/{id}/content",
        Viewer,
        NoBody,
        "200",
        "#binary",
        socket_only
    ),
    socket!(
        RunStream,
        "GET",
        "/api/cards/{card}/run-stream",
        Viewer,
        NoBody,
        "200",
        "#stream",
        socket_only
    ),
    socket!(
        ChatStream,
        "POST",
        "/api/chat/stream",
        Operator,
        Json("ChatRequest"),
        "200",
        "#stream",
        socket_only
    ),
    socket!(
        Attachment,
        "GET",
        "/api/attachments/{id}/content",
        Viewer,
        NoBody,
        "200",
        "#binary",
        socket_only
    ),
    socket!(
        Screenshot,
        "GET",
        "/api/screenshots/{id}",
        Viewer,
        NoBody,
        "200",
        "#png",
        socket_only
    ),
    socket!(
        PhonePatch,
        "GET",
        "/api/cards/{card}/review/patch",
        Viewer,
        socket_only
    ),
];

fn socket_only(_: &Api, _: &Call<'_>) -> (u16, String) {
    not_found("not found")
}

pub(super) fn socket(method: &str, parts: &[&str]) -> Option<Socket> {
    SOCKET_ROUTES.iter().find_map(|route| {
        let socket = route.socket?;
        let nonempty_id = matches!(
            socket,
            Socket::Transfer | Socket::RunStream | Socket::Attachment
        );
        (route.matches(method, parts) && (!nonempty_id || !parts[2].is_empty())).then_some(socket)
    })
}

pub(super) static MESSAGING: &[Route] = &[
    route!(
        "GET",
        "/api/messaging",
        Operator,
        NoBody,
        "200",
        "MessagingStatus",
        |api, _| api.messaging_status()
    ),
    route!(
        "PUT",
        "/api/messaging/{platform}",
        Operator,
        Json("MessagingConnect"),
        "200",
        "MessagingConnection",
        |api, req| api.messaging_connect(req.parts[2], req.body)
    ),
    route!(
        "DELETE",
        "/api/messaging/{platform}",
        Operator,
        NoBody,
        "200",
        "MessagingConnection",
        |api, req| api.messaging_disconnect(req.parts[2])
    ),
    json_route!(
        |api, req| api.messaging_credential(req.parts[2], req.parts[4], Some(req.body));
        "PUT", "/api/messaging/{platform}/credentials/{field}", Admin,
        Json("MessagingCredentialWrite"), "200", "MessagingCredentialPresence";
        signed_in; max_body_bytes [super::messaging_gateway::MAX_CREDENTIAL_BODY_BYTES]
    ),
    json_route!(
        |api, req| api.messaging_credential(req.parts[2], req.parts[4], None);
        "DELETE", "/api/messaging/{platform}/credentials/{field}", Admin,
        NoBody, "200", "MessagingCredentialPresence";
        signed_in; max_body_bytes [0]
    ),
    route!(
        "POST",
        "/api/messaging/{platform}/pair",
        Operator,
        Json("MessagingPairRequest"),
        "200",
        "MessagingPairCode",
        |api, req| api.messaging_pair(req.parts[2], req.body)
    ),
    route!(
        "PUT",
        "/api/messaging/{platform}/users/{user}",
        Operator,
        Json("MessagingUserSettings"),
        "200",
        "MessagingPeer",
        |api, req| api.messaging_user(req.parts[2], req.parts[4], req.body)
    ),
    route!(
        "POST",
        "/api/messaging/{platform}/test",
        Operator,
        Json("MessagingTest"),
        "200",
        "MessagingQueued",
        |api, req| api.messaging_test(req.parts[2], req.body)
    ),
];

mod inner;
mod outer;
pub(super) use inner::Inner;
pub(super) use outer::{
    Acp, Agents, Auth, Authenticated, BestOf, Boards, Cards, Chat, Checkpoints, Commands,
    Compaction, Concurrency, Environment, EventMemory, Extensions, Forge, Fs, Git, Hosts,
    Interactions, Knowledge, Lsp, Mcp, Memory, Messages, ModelRoutes, Notifications, Permissions,
    Plans, Plugins, Pricing, Profiles, Projects, Providers, Queue, Recipes, Registry, Review, Runs,
    Schedules, SessionNaming, Sessions, SkillsHub, Ssh, System, Terminal, Tools,
};

// The Strict-cookie auth helpers used the raw path; normal JSON routes
// accept a trailing slash. Keep those two matching rules at this seam.
pub(super) fn find(method: &str, path: &str, parts: &[&str]) -> Option<&'static Route> {
    let auth = if path.strip_prefix('/').is_some_and(|p| !p.ends_with('/')) {
        Auth::ROUTES
    } else {
        &[]
    };
    auth.iter()
        .chain(ordinary())
        .chain(NATIVE_ROUTES)
        .find(|route| route.matches(method, parts))
}

pub(super) fn operations() -> impl Iterator<Item = &'static Route> {
    Auth::ROUTES.iter().chain(ordinary()).chain(NATIVE_ROUTES)
}

pub(super) fn panel_operations() -> impl Iterator<Item = &'static Route> {
    operations().filter(|route| route.access != Access::NativeLaunchCredential)
}

static NATIVE_ROUTES: &[Route] = &[
    Route {
        native: Some(NativeControl::Status),
        ..route!(
            "GET",
            "/api/phone/status",
            NativeLaunchCredential,
            NoBody,
            "200",
            "",
            socket_only
        )
    },
    Route {
        native: Some(NativeControl::Pause),
        ..route!(
            "POST",
            "/api/phone/pause",
            NativeLaunchCredential,
            NoBody,
            "200",
            "",
            socket_only
        )
    },
    Route {
        native: Some(NativeControl::Resume),
        ..route!(
            "POST",
            "/api/phone/resume",
            NativeLaunchCredential,
            NoBody,
            "200",
            "",
            socket_only
        )
    },
];

pub(super) fn phone_control(method: &str, path: &str) -> Option<NativeControl> {
    NATIVE_ROUTES
        .iter()
        .find(|route| route.method == method && route.path == path)
        .and_then(|route| route.native)
}

#[derive(Serialize)]
pub(super) struct RoleHint {
    method: &'static str,
    path: &'static str,
    allowed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    required: Option<Role>,
}

pub(super) fn role_hints(role: Role) -> Vec<RoleHint> {
    panel_operations()
        .map(|route| {
            let needed = route.required_role().unwrap();
            let allowed = route.is_public() || role >= needed;
            RoleHint {
                method: route.method,
                path: route.path,
                allowed,
                required: (!allowed).then_some(needed),
            }
        })
        .collect()
}

fn ordinary() -> impl Iterator<Item = &'static Route> {
    [
        Authenticated::ROUTES,
        Review::ROUTES,
        SOCKET_ROUTES,
        MESSAGING,
        inner::ROUTES,
        Hosts::ROUTES,
        Ssh::ROUTES,
        Recipes::ROUTES,
        Profiles::ROUTES,
        EventMemory::ROUTES,
        SkillsHub::ROUTES,
        BestOf::ROUTES,
        Environment::ROUTES,
        Forge::ROUTES,
        Sessions::ROUTES,
        Knowledge::ROUTES,
        Plans::ROUTES,
        Memory::ROUTES,
        Git::ROUTES,
        Providers::ROUTES,
        Pricing::ROUTES,
        Schedules::ROUTES,
        Chat::ROUTES,
        Boards::ROUTES,
        Runs::ROUTES,
        Agents::ROUTES,
        Plugins::ROUTES,
        Extensions::ROUTES,
        Mcp::ROUTES,
        Acp::ROUTES,
        Registry::ROUTES,
        Permissions::ROUTES,
        Fs::ROUTES,
        Terminal::ROUTES,
        Interactions::ROUTES,
        Messages::ROUTES,
        Checkpoints::ROUTES,
        Queue::ROUTES,
        Commands::ROUTES,
        ModelRoutes::ROUTES,
        Notifications::ROUTES,
        Lsp::ROUTES,
        Concurrency::ROUTES,
        SessionNaming::ROUTES,
        Compaction::ROUTES,
        Tools::ROUTES,
        Projects::ROUTES,
        Cards::ROUTES,
        System::ROUTES,
    ]
    .into_iter()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn all_tool_policy_write_routes_require_admin() {
        for route in operations()
            .filter(|route| route.method == "PUT" && route.path.starts_with("/api/permissions/"))
        {
            assert!(
                matches!(route.access, Access::Role(Role::Admin)),
                "Policy write must require Admin: {}",
                route.path
            );
        }
    }

    #[test]
    fn schedule_and_event_memory_role_matrix_is_stable_and_documented() {
        use serde_json::json;

        // 6.18 (t_f6adc678): the audited families keep their effective matrix.
        // General schedules: reads viewer, writes admin. Recipe and card-target
        // schedules: reads viewer, writes operator. Profile event memory: reads
        // viewer, writes operator, purge admin. Board event memory: reads
        // operator, purge admin. A role change must update the docs and the
        // OpenAPI projection in the same commit.
        let pinned: &[(&str, &str, Role)] = &[
            ("GET", "/api/schedules", Viewer),
            ("POST", "/api/schedules", Admin),
            ("POST", "/api/schedules/run-due", Admin),
            ("POST", "/api/schedules/{id}/run", Admin),
            ("POST", "/api/schedules/{id}/enable", Admin),
            ("DELETE", "/api/schedules/{id}", Admin),
            ("GET", "/api/projects/{project}/recipes/schedules", Viewer),
            (
                "POST",
                "/api/projects/{project}/recipes/{name}/schedule",
                Operator,
            ),
            (
                "POST",
                "/api/projects/{project}/recipes/schedules/{id}/run",
                Operator,
            ),
            (
                "POST",
                "/api/projects/{project}/recipes/schedules/{id}/enable",
                Operator,
            ),
            (
                "DELETE",
                "/api/projects/{project}/recipes/schedules/{id}/delete",
                Operator,
            ),
            ("POST", "/api/cards/{card}/schedule", Operator),
            (
                "GET",
                "/api/projects/{project}/profiles/{profile}/event-memory",
                Viewer,
            ),
            (
                "PUT",
                "/api/projects/{project}/profiles/{profile}/event-memory/mode",
                Operator,
            ),
            (
                "GET",
                "/api/projects/{project}/profiles/{profile}/event-memory/events",
                Viewer,
            ),
            (
                "GET",
                "/api/projects/{project}/profiles/{profile}/event-memory/facts",
                Viewer,
            ),
            (
                "POST",
                "/api/projects/{project}/profiles/{profile}/event-memory/facts",
                Operator,
            ),
            (
                "PUT",
                "/api/projects/{project}/profiles/{profile}/event-memory/facts/{fact}",
                Operator,
            ),
            (
                "DELETE",
                "/api/projects/{project}/profiles/{profile}/event-memory/facts/{fact}",
                Operator,
            ),
            (
                "GET",
                "/api/projects/{project}/profiles/{profile}/event-memory/episodes",
                Viewer,
            ),
            (
                "DELETE",
                "/api/projects/{project}/profiles/{profile}/event-memory/events/{seq}",
                Admin,
            ),
            (
                "GET",
                "/api/projects/{project}/event-memory/events",
                Operator,
            ),
            (
                "DELETE",
                "/api/projects/{project}/event-memory/events/{seq}",
                Admin,
            ),
        ];
        let is_family = |path: &str| {
            path.contains("/schedules")
                || path.ends_with("/schedule")
                || path.contains("/event-memory")
        };
        let mut catalogued: Vec<(&str, &str, Role)> = operations()
            .filter(|route| is_family(route.path))
            .map(|route| (route.method, route.path, route.required_role().unwrap()))
            .collect();
        let mut expected: Vec<(&str, &str, Role)> = pinned.to_vec();
        catalogued.sort_unstable();
        expected.sort_unstable();
        assert_eq!(
            catalogued, expected,
            "role matrix drift in the audited schedule and event-memory families"
        );
        // The panel projection documents the same role for every family route.
        // The document keys operations by lower-case verb.
        let document = crate::server::openapi_document();
        for (method, path, role) in pinned {
            assert_eq!(
                document["paths"][path][method.to_ascii_lowercase()]["x-entropy-role"],
                json!(role.key()),
                "OpenAPI does not document the effective role for {method} {path}"
            );
        }
    }

    #[test]
    fn catalogue_entries_have_unique_methods_and_paths_and_declare_shapes() {
        let mut seen = HashSet::new();
        let mut prior: Vec<&Route> = Vec::new();
        for route in operations() {
            assert!(route.path.starts_with("/api/"));
            // A template's parameter name is not part of its match.
            let parts: Vec<_> = route.path[1..].split('/').collect();
            let pattern: Vec<_> = parts
                .iter()
                .map(|p| if p.starts_with('{') { "{}" } else { p })
                .collect();
            assert!(
                seen.insert((route.method, pattern)),
                "duplicate {} {}",
                route.method,
                route.path
            );
            assert!(
                prior
                    .iter()
                    .all(|earlier| !earlier.matches(route.method, &parts)),
                "shadowed {} {}",
                route.method,
                route.path
            );
            prior.push(route);
            assert_eq!(
                route.native.is_some(),
                route.access == Access::NativeLaunchCredential
            );
            if let Json(schema) = route.request {
                assert!(!schema.is_empty());
            }
            assert!(!route.response.status.is_empty());
        }
        assert!(prior
            .iter()
            .any(|r| r.method == "PUT" && r.path == "/api/messaging/{platform}"));
    }
    /// A literal path wins over a template, so it must not ask for less.
    #[test]
    fn literal_paths_do_not_lower_the_role_of_their_template() {
        for literal in operations().filter(|r| !r.path.contains('{')) {
            let parts: Vec<_> = literal.path[1..].split('/').collect();
            for template in
                operations().filter(|r| r.path.contains('{') && r.matches(literal.method, &parts))
            {
                assert!(
                    literal.required_role() >= template.required_role(),
                    "{} {} asks for less than {}",
                    literal.method,
                    literal.path,
                    template.path
                );
            }
        }
    }

    #[test]
    fn panel_role_hints_match_authorization() {
        use crate::controller::Controller;
        use serde_json::{json, Map, Value};
        use std::sync::Arc;

        let controller =
            Controller::open_fixture(&Controller::scratch("route-role-hints"), 1).unwrap();
        // The same session store and authorization used by HTTP requests.
        let mut api = Api::new(Arc::new(controller));
        api.require_auth = true;
        let mut fixtures = Map::new();
        let mut ids: Vec<_> = panel_operations()
            .flat_map(|route| route.path.split('/').skip(2))
            .filter(|part| !part.starts_with('{'))
            .collect();
        ids.extend([
            "card-fixture",
            "provider-123",
            "name%20with%20spaces",
            "name%2Fwith%2Fslash",
        ]);
        ids.sort_unstable();
        ids.dedup();
        let mut paths = std::collections::BTreeMap::new();
        for route in panel_operations() {
            for id in &ids {
                let path = route
                    .path
                    .split('/')
                    .map(|piece| if piece.starts_with('{') { *id } else { piece })
                    .collect::<Vec<_>>()
                    .join("/");
                let parts: Vec<_> = path[1..].split('/').collect();
                let matched = find(route.method, &path, &parts).unwrap();
                let export = matches!(*id, "card-fixture" | "name%2Fwith%2Fslash")
                    || matched.path != route.path;
                *paths.entry((route.method, path)).or_insert(false) |= export;
            }
        }
        for role in [Role::Viewer, Role::Operator, Role::Admin, Role::Owner] {
            let name = role.key();
            let auth = &api.controller.auth;
            auth.set_password(name, role, "route-fixture").unwrap();
            let session = auth.authenticate(name, "route-fixture").unwrap().unwrap();
            let token = session.token.as_str();
            let (status, text) = api.handle_with_auth("GET", "/api/auth/state", "", Some(token));
            assert_eq!(status, 200);
            let state: Value = serde_json::from_str(&text).unwrap();
            let hint_list = state["route_hints"].as_array().unwrap();
            assert_eq!(hint_list.len(), panel_operations().count());
            let (status, text) = api.handle("GET", &format!("/api/auth/session?token={token}"), "");
            assert_eq!(status, 200);
            let session_payload: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(session_payload["route_hints"], state["route_hints"]);
            let mut rows = Vec::new();
            for ((method, path), export) in &paths {
                // Authorize without calling the handler: some operations would
                // mutate state, and most generated IDs do not exist.
                let result = api.authorize(method, path, Some(token));
                let parts: Vec<_> = path[1..].split('/').collect();
                let found = panel_operations()
                    .position(|entry| entry.matches(method, &parts))
                    .unwrap();
                let hint = &hint_list[found];
                let required = result
                    .as_ref()
                    .err()
                    .map(|(status, text)| {
                        assert_eq!(*status, 403);
                        serde_json::from_str::<Value>(text).unwrap()["required"].clone()
                    })
                    .unwrap_or(Value::Null);
                assert_eq!(hint["allowed"], result.is_ok(), "{role:?} {method} {path}");
                assert_eq!(hint["required"], required, "{role:?} {method} {path}");
                // Keep a representative path for each operation plus every
                // case in which a reserved word changes the route match.
                if *export {
                    rows.push(json!([method, path, required]));
                }
            }
            fixtures.insert(name.into(), json!({"hints":hint_list, "cases":rows}));
        }
        let mut fixture = json!({"roles":fixtures});
        fixture.sort_all_objects();
        if std::env::var("ENTROPY_GENERATE_PANEL").as_deref() == Ok("1") {
            use crate::contract_output::write;
            write("controller-route-hints.json", &format!("{fixture}\n")).unwrap();
            write("openapi.json", crate::server::openapi::served()).unwrap();
        }
    }
}
