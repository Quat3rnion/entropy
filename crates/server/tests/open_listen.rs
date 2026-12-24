//! A controller with sign-in off does not listen on a network address unless
//! the operator allows it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Server {
    root: std::path::PathBuf,
    child: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn start(name: &str, env: &[(&str, &str)]) -> Server {
    let root = std::env::temp_dir().join(format!("entropy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("models-dev.json"), r#"{"fixture":{"models":{}}}"#).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_entropy-server"));
    command
        .env("ENTROPY_STATE_DIR", &root)
        .env("ENTROPY_LISTEN", "0.0.0.0:0")
        .env("ENTROPY_MDNS", "0")
        .env("ENTROPY_MODELS_DEV_URL", "http://127.0.0.1:0")
        .env_remove("ENTROPY_REQUIRE_AUTH")
        .env_remove("ENTROPY_ALLOW_OPEN_LISTEN")
        .env_remove("ENTROPY_LOCAL_APP")
        .env_remove("ENTROPY_WEB_DIR")
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Server {
        child: command.spawn().unwrap(),
        root,
    }
}

fn port(server: &mut Server) -> u16 {
    let mut line = String::new();
    BufReader::new(server.child.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    line.split_whitespace()
        .find_map(|word| word.strip_prefix("0.0.0.0:"))
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("no listen line: {line:?}"))
}

fn status(port: u16, host: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
    write!(
        stream,
        "GET /api/projects HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = [0_u8; 12];
    stream.read_exact(&mut response).unwrap();
    String::from_utf8_lossy(&response[9..]).into_owned()
}

#[test]
fn open_network_listener_needs_an_explicit_setting() {
    let mut server = start("open-refused", &[]);
    let deadline = Instant::now() + TEST_WAIT;
    let exit = loop {
        if let Some(exit) = server.child.try_wait().unwrap() {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "the controller listens with sign-in off"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!exit.success());
    let mut error = String::new();
    server
        .child
        .stderr
        .as_mut()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(error.contains("ENTROPY_REQUIRE_AUTH=1"), "{error}");
    assert!(error.contains("ENTROPY_ALLOW_OPEN_LISTEN=1"), "{error}");
    // A refused start does not open the state, so it recovers nothing.
    assert!(!server.root.join("controller.lock").exists());
    assert!(!server.root.join("board.db").exists());
}

#[test]
fn allowed_open_listener_takes_addresses_but_not_foreign_names() {
    let mut server = start("open-allowed", &[("ENTROPY_ALLOW_OPEN_LISTEN", "1")]);
    let port = port(&mut server);
    for host in ["192.0.2.7:80", "[2001:db8::1]:80", "localhost"] {
        assert_eq!(status(port, host), "200", "{host}");
    }
    assert_eq!(status(port, "attacker.example"), "403");
}

#[test]
fn sign_in_allows_a_network_listener() {
    let mut server = start("open-signed", &[("ENTROPY_REQUIRE_AUTH", "1")]);
    let port = port(&mut server);
    assert_eq!(status(port, "entropy.example"), "401");
}
