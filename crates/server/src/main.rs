//! Single-host controller HTTP service.

use harness::controller::Controller;
use harness::server::Api;
use std::path::PathBuf;
use std::sync::Arc;

fn main() {
    let state = std::env::var("ENTROPY_STATE_DIR")
        .unwrap_or_else(|_| "/var/lib/entropy".to_string());
    let addr = std::env::var("ENTROPY_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let capacity: usize = std::env::var("ENTROPY_CAPACITY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let dir = PathBuf::from(&state);
    let controller = Controller::open(&dir, capacity)
        .unwrap_or_else(|err| panic!("cannot open controller state {state}: {err}"));
    let api = Arc::new(Api::new(Arc::new(controller)));
    println!("entropy controller listening on {addr} (state {state})");
    if let Err(err) = api.serve(&addr) {
        eprintln!("server error: {err}");
        std::process::exit(1);
    }
}
