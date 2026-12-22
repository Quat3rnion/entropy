//! The controller contract is generated from the route catalogue: the
//! controller serves it and the `generate_openapi` example saves the same
//! bytes for clients. No test reads a saved artifact, so a clean checkout
//! runs the suite unchanged.
use serde_json::Value;

/// The canonical wire format of the contract: pretty JSON with one trailing
/// newline — the bytes the controller serves and the example saves. Computed
/// here independently so the parity checks pin the format itself.
fn canonical_wire() -> String {
    format!(
        "{}\n",
        serde_json::to_string_pretty(&harness::server::openapi_document()).unwrap()
    )
}

#[test]
fn openapi_matches_panel_route_inventory() {
    use harness::{auth::Role, controller::Controller, server::Api};
    use std::{collections::BTreeSet, sync::Arc};

    let spec: Value = serde_json::from_str(&canonical_wire()).unwrap();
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
    let controller =
        Controller::open_fixture(&Controller::scratch("m95-route-inventory"), 1).unwrap();
    let api = Arc::new(Api::new(Arc::new(controller)));
    // The hints come from the same session store and role catalogue the HTTP
    // surface serves, so the inventory stays a real comparison without a
    // saved fixture.
    for role in [Role::Viewer, Role::Operator, Role::Admin, Role::Owner] {
        let name = role.key();
        api.controller
            .auth
            .set_password(name, role, "m95-route-inventory")
            .unwrap();
        let session = api
            .controller
            .auth
            .authenticate(name, "m95-route-inventory")
            .unwrap()
            .unwrap();
        let (status, text) =
            api.handle_with_auth("GET", "/api/auth/state", "", Some(session.token.as_str()));
        assert_eq!(status, 200);
        let state: Value = serde_json::from_str(&text).unwrap();
        let hints: BTreeSet<_> = state["route_hints"]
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
            panic!("OpenAPI and {role:?} panel routes differ at {route:?}. Check the router, then regenerate the panel contracts with ENTROPY_GENERATE_PANEL=1 cargo test --locked -p harness --lib panel_role_hints_match_authorization workflow_hints_match_the_phase_transitions (see AGENTS.md).");
        }
    }
}

#[test]
fn openapi_matches_controller_router() {
    use harness::{controller::Controller, server::Api};
    use std::sync::Arc;

    let controller =
        Controller::open_fixture(&Controller::scratch("m95-router-parity"), 1).unwrap();
    let owner = controller
        .auth
        .setup_owner("m95-router", "m95-router-parity")
        .unwrap()
        .unwrap();
    let api = Api::new(Arc::new(controller));
    // Parity: the router serves exactly the canonical contract bytes. The
    // socket variant below checks the same document over real HTTP.
    let (status, served) =
        api.handle_with_auth("GET", "/api/openapi.json", "", Some(owner.token.as_str()));
    assert_eq!(status, 200);
    assert_eq!(
        served,
        canonical_wire(),
        "the router does not serve the canonical contract"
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
    assert_eq!(
        payload,
        serde_json::from_str::<Value>(&canonical_wire()).unwrap()
    );
}
