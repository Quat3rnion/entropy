//! One declaration per operation. The catalogue owns route matching; the
//! handler owns the operation and its business rules.

use super::Api;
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
}

pub(super) struct Route {
    pub method: &'static str,
    pub path: &'static str,
    pub role: Role,
    pub request: RequestShape,
    pub response: ResponseShape,
    handler: Handler,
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

use RequestShape::{Json, None};
use Role::Operator;

macro_rules! route {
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
            handler: Handler::Function($handler),
        }
    };
}

pub(super) static MESSAGING: &[Route] = &[
    route!(
        "GET",
        "/api/messaging",
        Operator,
        None,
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
        None,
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
pub(super) use inner::Inner;

pub(super) fn operations() -> impl Iterator<Item = &'static Route> {
    MESSAGING.iter().chain(inner::ROUTES)
}

pub(super) fn inner(method: &str, parts: &[&str]) -> Option<&'static Route> {
    inner::ROUTES
        .iter()
        .find(|route| route.matches(method, parts))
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
