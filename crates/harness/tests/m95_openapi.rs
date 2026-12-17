//! The generated contract is both saved for clients and served by the controller.
use serde_json::Value;

const SPEC: &str = include_str!("../src/server/openapi.json");

#[test]
fn openapi_matches_panel_route_inventory() {
    use std::collections::BTreeSet;

    let spec: Value = serde_json::from_str(SPEC).unwrap();
    let mut operations = BTreeSet::new();
    for (path, item) in spec["paths"].as_object().unwrap() {
        for method in item.as_object().unwrap().keys() {
            if matches!(
                method.as_str(),
                "get" | "put" | "post" | "delete" | "patch" | "head" | "options" | "trace"
            ) {
                operations.insert((method.to_ascii_uppercase(), path.clone()));
            }
        }
    }
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../web/test/fixtures/controller-route-hints.json"
    ))
    .unwrap();
    for (role, data) in fixture["roles"].as_object().unwrap() {
        let hints: BTreeSet<_> = data["hints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hint| {
                (
                    hint["method"].as_str().unwrap().to_owned(),
                    hint["path"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        if let Some(route) = operations.symmetric_difference(&hints).next() {
            panic!("OpenAPI and {role} panel routes differ at {route:?}. Check the router, then regenerate web/test/fixtures/controller-route-hints.json with ENTROPY_UPDATE_PANEL_FIXTURES=1 cargo test -p harness --lib panel_role_hints_match_authorization (see AGENTS.md).");
        }
    }
}

#[test]
fn openapi_matches_controller_router() {
    let generated = format!(
        "{}\n",
        serde_json::to_string_pretty(&harness::server::openapi_document()).unwrap()
    );
    assert!(
        generated == SPEC,
        "OpenAPI contract changed; regenerate OpenAPI"
    );
    assert_eq!(
        harness::server::openapi_exclusions().collect::<Vec<_>>(),
        [
            ("GET", "/api/phone/status"),
            ("POST", "/api/phone/pause"),
            ("POST", "/api/phone/resume"),
        ]
    );
}

#[test]
fn native_controls_require_the_launch_credential_and_unknown_routes_do_not_dispatch() {
    use harness::{controller::Controller, server::Api};
    use std::{sync::Arc, time::Duration};

    let ctl = Controller::open_fixture(&Controller::scratch("m95-native-catalogue"), 1).unwrap();
    let owner = ctl
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    use harness::auth::Role;
    ctl.auth
        .set_password("viewer", Role::Viewer, "fixture-pass")
        .unwrap();
    let viewer = ctl
        .auth
        .authenticate("viewer", "fixture-pass")
        .unwrap()
        .unwrap();
    let panel = ctl.dir.join("test-panel");
    std::fs::create_dir_all(panel.join("api/assets")).unwrap();
    std::fs::write(panel.join("index.html"), "<title>test panel</title>").unwrap();
    std::fs::write(
        panel.join("api/assets/unregistered.js"),
        "// not an API route",
    )
    .unwrap();
    let api = Arc::new(
        Api::new(Arc::new(ctl))
            .with_phone_token("fixture-launch".into())
            .with_panel(&panel)
            .unwrap(),
    );
    let sock = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", sock.server_addr());
    let served = api.clone();
    std::thread::spawn(move || served.serve_bound(sock).unwrap());
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    for (method, path) in harness::server::openapi_exclusions() {
        assert_eq!(
            api.handle(method, path, "").0,
            403,
            "direct call bypassed the launch gate"
        );
        let send = |header: Option<&str>| {
            let mut request = client
                .request(method.parse().unwrap(), format!("{base}{path}"))
                .bearer_auth(&owner.token)
                .header("Cookie", "entropy_phone=fixture-launch");
            if let Some(value) = header {
                request = request.header("X-Entropy-Phone", value);
            }
            request.send().unwrap().status().as_u16()
        };
        assert_eq!(send(None), 403);
        assert_eq!(send(Some("wrong")), 403);
        assert_eq!(send(Some("fixture-launch")), 200);
    }

    api.controller.auth.set_required(true).unwrap();
    for path in [
        "/api/phone/unknown",
        "/api/plugins/demo/ui/unregistered",
        "/api/hosts/keys/unknown",
        "/api/cards/card-123/run-stream/unknown",
        "/api/assets/unregistered.js",
    ] {
        assert_eq!(api.handle("GET", path, "").0, 401);
        assert_eq!(
            api.handle_with_auth("GET", path, "", Some(&viewer.token)).0,
            404
        );
        let response = client
            .get(format!("{base}{path}"))
            .bearer_auth(&viewer.token)
            .header("X-Entropy-Phone", "fixture-launch")
            .send()
            .unwrap();
        assert_eq!(response.status().as_u16(), 404, "{path}");
    }
}

#[test]
fn controller_serves_the_openapi_document_over_http() {
    use harness::{controller::Controller, server::Api};
    use std::{sync::Arc, time::Duration};
    let controller = Controller::open_fixture(&Controller::scratch("m95-openapi"), 1).unwrap();
    let owner = controller
        .auth
        .setup_owner("m95", "m95-openapi-fixture")
        .unwrap()
        .unwrap();
    let api = Arc::new(Api::new(Arc::new(controller)));
    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api/openapi.json", socket.server_addr());
    std::thread::spawn(move || api.serve_bound(socket).unwrap());
    let response = reqwest::blocking::Client::new()
        .get(url)
        .timeout(Duration::from_secs(10))
        .bearer_auth(owner.token)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()["Content-Type"], "application/json");
    let payload: Value = response.json().unwrap();
    assert_eq!(payload["openapi"], "3.1.0");
    assert!(payload["paths"]["/api/chat/stream"]["post"].is_object());
    assert_eq!(payload, serde_json::from_str::<Value>(SPEC).unwrap());
}
