//! Single-host controller HTTP service.

use harness::controller::Controller;
use harness::server::Api;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;

fn main() {
    let state =
        std::env::var("ENTROPY_STATE_DIR").unwrap_or_else(|_| "/var/lib/entropy".to_string());
    let addr = std::env::var("ENTROPY_LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let capacity: usize = std::env::var("ENTROPY_CAPACITY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let dir = PathBuf::from(&state);
    let args: Vec<_> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("messaging-secret")) {
        let result = (|| {
            let [_, platform, field] = args.as_slice() else {
                return Err(
                    "Usage: entropy-server messaging-secret PLATFORM FIELD < private-file"
                        .to_string(),
                );
            };
            let mut value = String::new();
            io::stdin()
                .take(32_771)
                .read_to_string(&mut value)
                .map_err(|_| "Cannot read the private value.")?;
            harness::messaging::gateway::save_credential(
                &dir,
                platform.parse()?,
                field,
                value.trim_end_matches(['\r', '\n']),
            )
        })();
        match result {
            Ok(()) => println!("Messaging value stored."),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    let controller = Controller::open(&dir, capacity)
        .unwrap_or_else(|err| panic!("cannot open controller state {state}: {err}"));
    let api = Arc::new(Api::new(Arc::new(controller)));
    println!("entropy controller listening on {addr} (state {state})");
    if let Err(err) = api.serve(&addr) {
        eprintln!("server error: {err}");
        std::process::exit(1);
    }
}
