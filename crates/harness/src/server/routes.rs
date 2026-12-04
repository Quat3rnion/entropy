//! One declaration per operation. The catalogue owns route matching; the
//! handler owns the operation and its business rules.

use super::{not_found, Api};
use crate::auth::Role;

#[derive(Clone, Copy)]
pub(super) enum RequestShape {
    None,
    Json(&'static str),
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
}

pub(super) struct Route {
    pub method: &'static str,
    pub path: &'static str,
    pub role: Role,
    pub request: RequestShape,
    pub response: ResponseShape,
    pub socket: Option<Socket>,
    handler: Handler,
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

#[derive(Clone, Copy)]
enum Handler {
    Function(fn(&Api, &Call<'_>) -> (u16, String)),
    Inner(Inner),
}

impl Route {
    pub(super) fn dispatch(&self, api: &Api, call: &Call<'_>) -> (u16, String) {
        match self.handler {
            Handler::Function(handle) => handle(api, call),
            Handler::Inner(op) => {
                api.dispatch_json(op, call.method, call.parts, call.path, call.body)
            }
        }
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
use Role::Operator;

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

macro_rules! route {
    ($method:tt, $path:literal, $role:expr, $handler:expr) => {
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
    ($method:literal, $path:literal, $role:expr, $input:expr, $status:literal, $output:literal, $handler:expr) => {
        Route {
            method: $method,
            path: $path,
            role: $role,
            request: $input,
            response: ResponseShape {
                status: $status,
                schema: $output,
            },
            socket: Option::None,
            handler: Handler::Function($handler),
        }
    };
}

macro_rules! socket {
    ($lane:ident, $($route:tt)*) => {
        Route { socket: Some(Socket::$lane), ..route!($($route)*) }
    };
}

static SOCKET_ROUTES: &[Route] = &[
    socket!(Message, "POST", "/api/messages", Operator, |api, call| api
        .send_json_message(call.body, call.token)),
    socket!(
        Transfer,
        "GET",
        "/api/transfers/{id}/content",
        Role::Viewer,
        NoBody,
        "200",
        "#binary",
        socket_only
    ),
    socket!(
        RunStream,
        "GET",
        "/api/cards/{card}/run-stream",
        Role::Viewer,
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
        Role::Viewer,
        NoBody,
        "200",
        "#binary",
        socket_only
    ),
    socket!(
        Screenshot,
        "GET",
        "/api/screenshots/{id}",
        Role::Viewer,
        NoBody,
        "200",
        "#png",
        socket_only
    ),
    socket!(
        PhonePatch,
        "GET",
        "/api/cards/{card}/review/patch",
        Role::Viewer,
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
    Auth, Authenticated, BestOf, Environment, Hosts, Profiles, Recipes, Review, SkillsHub,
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
        .find(|route| route.matches(method, parts))
}

pub(super) fn operations() -> impl Iterator<Item = &'static Route> {
    Auth::ROUTES.iter().chain(ordinary())
}

fn ordinary() -> impl Iterator<Item = &'static Route> {
    [
        Authenticated::ROUTES,
        Review::ROUTES,
        SOCKET_ROUTES,
        MESSAGING,
        inner::ROUTES,
        Hosts::ROUTES,
        Recipes::ROUTES,
        Profiles::ROUTES,
        SkillsHub::ROUTES,
        BestOf::ROUTES,
        Environment::ROUTES,
    ]
    .into_iter()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalogue_entries_have_unique_methods_and_paths_and_declare_shapes() {
        let mut seen = HashSet::new();
        for route in operations() {
            assert!(route.path.starts_with("/api/"));
            assert!(seen.insert((route.method, route.path)));
            assert_eq!(
                route.role,
                super::super::minimum_role(route.method, route.path)
            );
            if let Json(schema) = route.request {
                assert!(!schema.is_empty());
            }
            assert!(!route.response.status.is_empty());
        }
        assert!(seen.contains(&("PUT", "/api/messaging/{platform}")));
    }
}
