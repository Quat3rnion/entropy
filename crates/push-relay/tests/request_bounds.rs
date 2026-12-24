//! The relay bounds each request before it can allocate or hold a worker.
//! These tests run the real binary and speak raw TCP to it.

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
    fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("relay-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("key"), [7u8; 32]).expect("key");
        let mut child = Command::new(env!("CARGO_BIN_EXE_entropy-push-relay"))
            .env_clear()
            .env("ENTROPY_RELAY_LISTEN", "127.0.0.1:0")
            .env("ENTROPY_RELAY_KEY_FILE", dir.join("key"))
            .env("ENTROPY_RELAY_DB", dir.join("relay.db"))
            .env("ENTROPY_RELAY_UNIFIEDPUSH_ORIGINS", "https://push.example")
            .stderr(Stdio::piped())
            .spawn()
            .expect("start relay");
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

    fn send(&self, raw: &str) -> TcpStream {
        let mut stream = TcpStream::connect(&self.address).expect("connect relay");
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .expect("timeout");
        stream.write_all(raw.as_bytes()).expect("write");
        stream
    }

    /// The whole answer, up to the close. A reset counts as a close.
    fn answer(&self, raw: &str) -> String {
        let mut answer = Vec::new();
        if let Err(error) = self.send(raw).read_to_end(&mut answer) {
            assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset, "{raw}");
        }
        String::from_utf8_lossy(&answer).into_owned()
    }

    fn assert_serving(&mut self) {
        let body = r#"{"controller_id":"c","registration_id":"r","capability":"AAAA"}"#;
        let answer = self.answer(&format!(
            "POST /v1/wake HTTP/1.1\r\nHost: relay\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));
        assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");
        assert!(answer.contains("unknown_binding"), "{answer}");
        assert!(self.child.try_wait().expect("status").is_none());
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
fn a_huge_declared_length_is_refused_without_an_allocation() {
    let mut relay = Relay::start();
    for length in ["1000000000000000", "18446744073709551615"] {
        // Once for each worker.
        for _ in 0..4 {
            let answer = relay.answer(&format!(
                "GET /x HTTP/1.1\r\nHost: relay\r\nContent-Length: {length}\r\n\r\n"
            ));
            assert!(
                answer.is_empty() || answer.starts_with("HTTP/1.1 4"),
                "{answer}"
            );
        }
        relay.assert_serving();
    }
}

#[test]
fn bodies_that_never_arrive_do_not_hold_the_workers() {
    let mut relay = Relay::start();
    let held: Vec<TcpStream> = (0..8)
        .map(|_| {
            relay
                .send("POST /v1/wake HTTP/1.1\r\nHost: relay\r\nContent-Length: 1073741824\r\n\r\n")
        })
        .chain((0..8).map(|_| {
            relay.send("POST /v1/wake HTTP/1.1\r\nHost: relay\r\nContent-Length: 4000\r\n\r\n")
        }))
        .collect();
    relay.assert_serving();
    drop(held);
}

#[test]
fn chunked_and_ambiguous_lengths_are_refused() {
    let mut relay = Relay::start();
    for head in [
        "Transfer-Encoding: chunked\r\n",
        "Content-Length: 2\r\nContent-Length: 3\r\n",
        "Content-Length: +2\r\n",
        "Content-Length : 2\r\n",
    ] {
        let answer = relay.answer(&format!(
            "POST /v1/wake HTTP/1.1\r\nHost: relay\r\n{head}\r\n"
        ));
        assert!(answer.starts_with("HTTP/1.1 4"), "{head}: {answer}");
    }
    let answer = relay.answer(&format!(
        "GET /x HTTP/1.1\r\nX-Long: {}\r\n\r\n",
        "a".repeat(20_000)
    ));
    assert!(
        answer.is_empty() || answer.starts_with("HTTP/1.1 431"),
        "{answer}"
    );
    relay.assert_serving();
}

#[test]
fn install_refusals_and_preflight_keep_their_headers() {
    let relay = Relay::start();
    let refused = relay.answer("POST /v1/enroll HTTP/1.1\r\nContent-Length: 8193\r\n\r\n");
    assert!(refused.starts_with("HTTP/1.1 413"), "{refused}");
    assert!(
        refused.contains("Access-Control-Allow-Origin: *"),
        "{refused}"
    );
    let preflight =
        relay.answer("OPTIONS /v1/enroll HTTP/1.1\r\nHost: relay\r\nConnection: close\r\n\r\n");
    assert!(preflight.starts_with("HTTP/1.1 204"), "{preflight}");
    assert!(
        preflight.contains("Access-Control-Allow-Methods: POST"),
        "{preflight}"
    );
}
