#![cfg(all(feature = "native", any(target_os = "linux", target_os = "windows")))]

//! `verify_controller` probes a candidate controller URL before the shell
//! replaces a working choice. Loopback fixtures only: no real network and
//! no controller state.

use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

const AUTH_STATE: &str = r#"{"required":false,"principal":null}"#;

fn json_header() -> Header {
    Header::from_bytes("Content-Type", "application/json").unwrap()
}

#[test]
fn verifies_a_reachable_controller_through_its_auth_state_endpoint() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.server_addr());
    let paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = paths.clone();
    let responder = std::thread::spawn(move || {
        while let Ok(Some(req)) = server.recv_timeout(TEST_WAIT) {
            sink.lock().expect("paths lock").push(req.url().to_string());
            if req.url() == "/" {
                let _ = req.respond(
                    Response::from_string("<html><div id=\"app\"></div></html>").with_header(
                        Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap(),
                    ),
                );
            } else {
                let _ = req.respond(Response::from_string(AUTH_STATE).with_header(json_header()));
            }
        }
    });
    let result = tauri::async_runtime::block_on(entropy_desktop::verify_controller(&origin));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        paths.lock().expect("paths lock").as_slice(),
        ["/api/auth/state", "/"]
    );
    drop(responder);
}

#[test]
fn rejects_an_api_only_controller() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        while let Ok(Some(req)) = server.recv_timeout(TEST_WAIT) {
            let _ = req.respond(Response::from_string(AUTH_STATE).with_header(json_header()));
        }
    });
    assert!(tauri::async_runtime::block_on(entropy_desktop::verify_controller(&origin)).is_err());
}

#[test]
fn rejects_an_http_failure() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.server_addr());
    let responder = std::thread::spawn(move || {
        while let Ok(Some(req)) = server.recv_timeout(TEST_WAIT) {
            let _ = req.respond(Response::from_string("nope").with_status_code(404));
        }
    });
    let result = tauri::async_runtime::block_on(entropy_desktop::verify_controller(&origin));
    let error = result.expect_err("a 404 is not a verified controller");
    assert!(error.contains("404"), "{error}");
    drop(responder);
}

#[test]
fn rejects_a_non_controller_response() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.server_addr());
    let responder = std::thread::spawn(move || {
        while let Ok(Some(req)) = server.recv_timeout(TEST_WAIT) {
            let _ = req.respond(Response::from_string("<html>").with_header(json_header()));
        }
    });
    let result = tauri::async_runtime::block_on(entropy_desktop::verify_controller(&origin));
    assert!(
        result.is_err(),
        "a non-JSON body is not a verified controller"
    );
    drop(responder);
}

#[test]
fn rejects_a_dead_address() {
    // Bind a loopback port, release it, and probe the same address: nothing
    // listens, so the probe must fail instead of hanging or passing.
    let server = Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.server_addr());
    drop(server);
    let result = tauri::async_runtime::block_on(entropy_desktop::verify_controller(&origin));
    assert!(
        result.is_err(),
        "a dead address is not a verified controller"
    );
}

#[test]
fn rejects_an_unparseable_url_without_touching_the_network() {
    let result = tauri::async_runtime::block_on(entropy_desktop::verify_controller("not a url"));
    assert!(result.is_err());
}
