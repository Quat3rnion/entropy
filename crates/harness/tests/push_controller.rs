use harness::{auth::Role, controller::Controller, server::Api};
use std::sync::Arc;

#[test]
fn registration_requires_a_session_even_without_panel_auth_and_defaults_disabled() {
    let c = Arc::new(Controller::open_fixture(&Controller::scratch("push-disabled"), 1).unwrap());
    let api = Api::new(c.clone());
    let path = "/api/push/registrations";
    assert_eq!(api.handle("POST", path, "{}").0, 401);
    c.auth
        .set_password("a", Role::Viewer, "password for a")
        .unwrap();
    let s = c.auth.authenticate("a", "password for a").unwrap().unwrap();
    assert_eq!(
        api.handle_with_auth("POST", path, "{}", Some(&s.token)).0,
        503
    );
    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}{path}", socket.server_addr());
    std::thread::spawn(move || Arc::new(api).serve_bound(socket).unwrap());
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(url)
        .bearer_auth(s.token)
        .header("Content-Type", "application/json")
        .body("{}")
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(response.headers()["cache-control"], "no-store");
}
