#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn sigterm_closes_an_in_flight_pricing_refresh_before_exit() {
    let state = harness::controller::Controller::scratch("pricing-shutdown");
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let (connected, request) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (socket, _) = server.accept().unwrap();
        socket.set_read_timeout(Some(TEST_WAIT)).unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        loop {
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            line.clear();
        }
        connected.send(reader).unwrap();
    });
    let mut service = Process(
        Command::new(env!("CARGO_BIN_EXE_entropy-server"))
            .env("ENTROPY_STATE_DIR", &state)
            .env("ENTROPY_LISTEN", "127.0.0.1:0")
            .env("ENTROPY_MODELS_DEV_URL", base)
            .env("ENTROPY_DISABLE_WORKSTATION_OVERLAY", "1")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
            .env_remove("ENTROPY_LOCAL_APP")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    // The controller registers the signal handler before starting pricing.
    let mut stream = request.recv_timeout(TEST_WAIT).unwrap();
    assert!(Command::new("kill")
        .args(["-TERM", &service.0.id().to_string()])
        .status()
        .unwrap()
        .success());
    assert_eq!(stream.read_line(&mut String::new()).unwrap(), 0);
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(status) = service.0.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "controller did not exit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::remove_dir_all(state).unwrap();
}
