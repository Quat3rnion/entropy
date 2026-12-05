use chrono::DateTime;
use harness::{controller::Controller, server::Api};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Barrier};
use std::time::Duration;
use tiny_http::{Header, Method, Request, Response, Server};

const GET: &str = "/api/updates";
const POST: &str = "/api/updates/check";
const RELEASES: &str = "/repos/Quat3rnion/entropy/releases";

fn result(api: &Api, method: &str, path: &str) -> Value {
    let (status, body) = api.handle(method, path, "");
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn mock() -> Server {
    Server::http("127.0.0.1:0").unwrap()
}

fn address(mock: &Server) -> SocketAddr {
    mock.server_addr().to_ip().unwrap()
}

fn fixture(dir: &Path, address: SocketAddr, clock: &Arc<AtomicI64>) -> Api {
    let clock = clock.clone();
    let controller = Controller::open_updates_fixture(dir, address, move || {
        DateTime::from_timestamp(clock.load(Relaxed), 0).unwrap()
    })
    .unwrap();
    Api::new(Arc::new(controller))
}

fn get_page(mock: &Server, page: u32) -> Request {
    let request = mock
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .expect("public metadata request");
    assert_eq!(request.method(), &Method::Get);
    assert_eq!(request.url(), format!("{RELEASES}?per_page=20&page={page}"));
    for name in ["Authorization", "Cookie", "Proxy-Authorization"] {
        assert!(!request.headers().iter().any(|h| h.field.equiv(name)));
    }
    request
}

fn reply(mock: &Server, page: u32, body: Value, next: bool) {
    let mut response = Response::from_string(body.to_string());
    if next {
        // The controller must not trust or follow this link's destination.
        let link = format!("<http://{}/do-not-follow>; rel=\"next\"", address(mock));
        response.add_header(Header::from_bytes("Link", link.as_str()).unwrap());
    }
    get_page(mock, page).respond(response).unwrap();
}

#[test]
fn update_routes_are_offline_in_standard_fixtures_and_require_configured_sign_in() {
    let dir = Controller::scratch("updates-offline");
    let api = Api::new(Arc::new(Controller::open_fixture(&dir, 1).unwrap()));
    let routes = [("GET", GET), ("POST", POST)];
    for (method, path) in routes {
        assert_eq!(
            result(&api, method, path),
            json!({"checked_at": null, "status": "unavailable", "release": null})
        );
    }
    assert_eq!(api.handle("POST", POST, "{}").0, 413);
    let auth = &api.controller.auth;
    auth.setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    auth.set_required(true).unwrap();
    auth.set_password("viewer", harness::auth::Role::Viewer, "fixture-password")
        .unwrap();
    let viewer = auth
        .authenticate("viewer", "fixture-password")
        .unwrap()
        .unwrap();
    for (method, path) in routes {
        assert_eq!(api.handle(method, path, "").0, 401);
        assert_eq!(
            api.handle_with_auth(method, path, "", Some(&viewer.token))
                .0,
            200
        );
    }
}

#[test]
fn automatic_and_manual_checks_share_semver_result_and_restart_throttles() {
    let dir = Controller::scratch("updates-cache");
    let mock = mock();
    let upstream = address(&mock);
    let clock = Arc::new(AtomicI64::new(1_767_225_600));
    let api = fixture(&dir, upstream, &clock);
    let barrier = Barrier::new(7);

    let first = std::thread::scope(|scope| {
        // All clients share the same check, regardless of the route used.
        let requests: Vec<_> = (0..6)
            .map(|i| {
                let barrier = &barrier;
                let api = &api;
                scope.spawn(move || {
                    barrier.wait();
                    if i % 2 == 0 {
                        result(api, "GET", GET)
                    } else {
                        result(api, "POST", POST)
                    }
                })
            })
            .collect();
        barrier.wait();
        reply(
            &mock,
            1,
            json!([
                {"tag_name":"v99.0.0","draft":true,"prerelease":false},
                {"tag_name":"v0.9.0","draft":false,"prerelease":false},
                {"tag_name":"v0.10.0-rc.2","draft":false,"prerelease":true},
                {"tag_name":"current","draft":false,"prerelease":false}
            ]),
            true,
        );
        reply(
            &mock,
            2,
            json!([
                {"tag_name":"v0.10.0-rc.10+build.17","draft":false,"prerelease":true,"html_url":"https://example.invalid/"},
                {"tag_name":"v0.10.0-rc.10+other","draft":false,"prerelease":true}
            ]),
            false,
        );
        let expected = json!({
            "checked_at": "2026-01-01T00:00:00Z", "status": "ok",
            "release": {
                "version": "0.10.0-rc.10+build.17", "tag": "v0.10.0-rc.10+build.17",
                "prerelease": true, "url": "https://github.com/Quat3rnion/entropy/releases/tag/v0.10.0-rc.10+build.17"
            }
        });
        for request in requests {
            assert_eq!(request.join().unwrap(), expected);
        }
        expected
    });
    drop(api);
    let api = fixture(&dir, upstream, &clock);
    clock.fetch_add(59, Relaxed);
    assert_eq!(result(&api, "GET", GET), first);
    assert_eq!(result(&api, "POST", POST), first);
    clock.fetch_add(1, Relaxed);

    let second = std::thread::scope(|scope| {
        let request = scope.spawn(|| result(&api, "POST", POST));
        reply(&mock, 1, json!([]), false);
        request.join().unwrap()
    });
    assert_eq!(
        second,
        json!({"checked_at":"2026-01-01T00:01:00Z","status":"ok","release":null})
    );
    clock.fetch_add(86_399, Relaxed);
    assert_eq!(result(&api, "GET", GET), second);
    clock.fetch_add(1, Relaxed);
    let unavailable = std::thread::scope(|scope| {
        let request = scope.spawn(|| result(&api, "GET", GET));
        get_page(&mock, 1)
            .respond(Response::from_string("private upstream text").with_status_code(429))
            .unwrap();
        request.join().unwrap()
    });
    assert_eq!(
        unavailable,
        json!({"checked_at":"2026-01-02T00:01:00Z","status":"unavailable","release":null})
    );
    assert!(mock.try_recv().unwrap().is_none());
    drop((api, mock));
    let restarted = fixture(&dir, upstream, &clock);
    assert_eq!(result(&restarted, "GET", GET), unavailable);
    assert_eq!(result(&restarted, "POST", POST), unavailable);
}

#[test]
fn an_incomplete_release_list_or_redirect_is_not_a_success() {
    let dir = Controller::scratch("updates-incomplete");
    let mock = mock();
    let clock = Arc::new(AtomicI64::new(1_767_225_600));
    let api = fixture(&dir, address(&mock), &clock);
    let capped = std::thread::scope(|scope| {
        let request = scope.spawn(|| result(&api, "GET", GET));
        for page in 1..=10 {
            reply(
                &mock,
                page,
                json!([{"tag_name":"v3.2.1","draft":false,"prerelease":false}]),
                true,
            );
        }
        request.join().unwrap()
    });
    assert_eq!(capped["status"], "unavailable");
    assert_eq!(capped["release"], Value::Null);

    clock.fetch_add(60, Relaxed);
    let redirected = std::thread::scope(|scope| {
        let request = scope.spawn(|| result(&api, "POST", POST));
        let response = Response::empty(302).with_header(
            Header::from_bytes("Location", format!("http://{}/redirect", address(&mock))).unwrap(),
        );
        get_page(&mock, 1).respond(response).unwrap();
        request.join().unwrap()
    });
    assert_eq!(redirected["status"], "unavailable");
    assert!(mock.try_recv().unwrap().is_none());
}
