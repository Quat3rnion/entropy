//! Rate limits per source, against the real binary behind a fake proxy.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Relay {
    child: Child,
    address: String,
    dir: PathBuf,
}

impl Relay {
    fn start(trusted: Option<&str>) -> Self {
        let dir = std::env::temp_dir().join(format!("relay-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("key"), [7u8; 32]).expect("key");
        let mut command = Command::new(env!("CARGO_BIN_EXE_entropy-push-relay"));
        command
            .env_clear()
            .env("ENTROPY_RELAY_LISTEN", "127.0.0.1:0")
            .env("ENTROPY_RELAY_KEY_FILE", dir.join("key"))
            .env("ENTROPY_RELAY_DB", dir.join("relay.db"))
            .env("ENTROPY_RELAY_UNIFIEDPUSH_ORIGINS", "https://push.example")
            .stderr(Stdio::piped());
        if let Some(trusted) = trusted {
            command.env("ENTROPY_RELAY_TRUSTED_PROXY", trusted);
        }
        let mut child = command.spawn().expect("start relay");
        let mut lines = BufReader::new(child.stderr.take().expect("stderr")).lines();
        let first = lines.next().expect("listen line").expect("read stderr");
        let address = first
            .strip_prefix("Relay listening on ")
            .unwrap_or_else(|| panic!("unexpected output: {first}"))
            .to_string();
        std::thread::spawn(move || lines.for_each(drop));
        Self {
            child,
            address,
            dir,
        }
    }

    fn status(&self, method: &str, path: &str, forwarded: &str) -> u16 {
        let body = if method == "POST" {
            r#"{"controller_id":"c","registration_id":"r","capability":"AAAA"}"#
        } else {
            ""
        };
        let mut stream = TcpStream::connect(&self.address).expect("connect relay");
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .expect("timeout");
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: relay\r\nX-Forwarded-For: {forwarded}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .expect("write");
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("no status: {answer}"))
    }

    fn exhaust(&self, forwarded: &str) {
        for _ in 0..60 {
            assert_eq!(self.status("GET", "/", forwarded), 405);
        }
        assert_eq!(self.status("GET", "/", forwarded), 429);
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_forwarded_address_is_ignored_without_a_trusted_proxy() {
    let relay = Relay::start(None);
    relay.exhaust("203.0.113.1");
    assert_eq!(relay.status("GET", "/", "203.0.113.2"), 429);
    // Other traffic does not use up the budget of controller wakes.
    assert_eq!(relay.status("POST", "/v1/wake", "203.0.113.2"), 404);
}

#[test]
fn a_trusted_proxy_gives_each_client_its_own_budget() {
    let relay = Relay::start(Some("127.0.0.1"));
    relay.exhaust("203.0.113.1");
    assert_eq!(relay.status("GET", "/", "203.0.113.2"), 405);
    // Only the address that the proxy added counts.
    assert_eq!(relay.status("GET", "/", "203.0.113.9, 203.0.113.1"), 429);
}
