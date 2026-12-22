//! A declared request body must not decide how much memory the controller
//! uses, and an unread body must not become a new request.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

struct Fixture {
    root: PathBuf,
    server: Child,
    port: u16,
}

impl Fixture {
    fn start(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("entropy-body-{}-{name}", std::process::id()));
        fs::create_dir_all(root.join("web/assets")).unwrap();
        fs::write(root.join("web/index.html"), "<title>Fixture</title>").unwrap();
        harness::controller::Controller::seed_fixture_catalog(&root.join("state")).unwrap();
        let mut server = Command::new(env!("CARGO_BIN_EXE_entropy-server"))
            .env("ENTROPY_STATE_DIR", root.join("state"))
            .env("ENTROPY_LISTEN", "127.0.0.1:0")
            .env("ENTROPY_REQUIRE_AUTH", "1")
            .env("ENTROPY_WEB_DIR", root.join("web"))
            .env("ENTROPY_MODELS_DEV_URL", "http://127.0.0.1:0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut first = String::new();
        BufReader::new(server.stdout.take().unwrap())
            .read_line(&mut first)
            .unwrap();
        let port = first
            .split_ascii_whitespace()
            .nth(4)
            .and_then(|addr| addr.strip_prefix("127.0.0.1:"))
            .and_then(|port| port.parse().ok())
            .expect("the controller did not report its port");
        Self { root, server, port }
    }

    fn connect(&self) -> TcpStream {
        let conn = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        conn
    }

    fn head(&self, method: &str, path: &str, extra: &str) -> String {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{extra}\r\n",
            self.port
        )
    }

    /// Everything until the server closes. A reset counts as a close.
    fn read_all(mut conn: TcpStream) -> String {
        let mut bytes = Vec::new();
        let _ = conn.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn assert_alive(&mut self) {
        assert!(
            self.server.try_wait().unwrap().is_none(),
            "the server ended"
        );
        let mut conn = self.connect();
        let request = self.head("GET", "/api/health", "Connection: close\r\n");
        conn.write_all(request.as_bytes()).unwrap();
        let answer = Self::read_all(conn);
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_very_large_declared_body_does_not_stop_the_controller() {
    let mut server = Fixture::start("large");
    for length in ["1000000000000000", "18446744073709551615"] {
        for (method, path) in [
            ("GET", "/"),
            ("GET", "/api/health"),
            ("GET", "/api/projects"),
            ("POST", "/api/auth/login"),
            ("POST", "/api/not-a-route"),
        ] {
            let mut conn = server.connect();
            let extra = format!("Content-Length: {length}\r\n");
            conn.write_all(server.head(method, path, &extra).as_bytes())
                .unwrap();
            conn.shutdown(Shutdown::Write).unwrap();
            let _ = Fixture::read_all(conn);
            server.assert_alive();
        }
    }
}

#[test]
fn an_unread_body_is_discarded_or_ends_the_connection() {
    let mut server = Fixture::start("unread");
    let next = server.head("GET", "/api/health", "Connection: close\r\n");

    // A body that fits is discarded, and the connection stays in use.
    let mut conn = server.connect();
    let first = server.head("GET", "/", "Content-Length: 200000\r\n");
    conn.write_all(first.as_bytes()).unwrap();
    conn.write_all(&vec![b'x'; 200_000]).unwrap();
    conn.write_all(next.as_bytes()).unwrap();
    let answer = Fixture::read_all(conn);
    assert_eq!(answer.matches("HTTP/1.1 200").count(), 2, "{answer}");

    // The rest of a body over the limit is never used as a request.
    let mut conn = server.connect();
    let first = server.head("GET", "/", "Content-Length: 200000000\r\n");
    conn.write_all(first.as_bytes()).unwrap();
    let _ = conn.write_all(&vec![b'x'; 64 * 1024 * 1024]);
    let _ = conn.write_all(next.as_bytes());
    let _ = conn.shutdown(Shutdown::Write);
    let answer = Fixture::read_all(conn);
    assert!(answer.matches("HTTP/1.1").count() <= 1, "{answer}");
    server.assert_alive();
}

#[test]
fn a_body_over_the_limit_is_refused_before_sign_in() {
    let mut server = Fixture::start("limit");
    let length = 300 * 1024;
    for path in ["/api/projects", "/api/auth/login", "/api/not-a-route"] {
        let mut conn = server.connect();
        let extra = format!(
            "Content-Type: application/json\r\nConnection: close\r\nContent-Length: {length}\r\n"
        );
        conn.write_all(server.head("POST", path, &extra).as_bytes())
            .unwrap();
        let _ = conn.write_all(&vec![b' '; length]);
        let answer = Fixture::read_all(conn);
        assert!(answer.starts_with("HTTP/1.1 413"), "{path}: {answer}");
    }
    server.assert_alive();
}

#[test]
fn a_request_head_and_a_chunk_line_have_a_limit() {
    let mut server = Fixture::start("head");
    let start = server.head("GET", "/api/health", "");
    let start = start.trim_end_matches("\r\n");
    let long = "a".repeat(200 * 1024);
    let many = "X-Many: a\r\n".repeat(500);
    for request in [
        format!("GET /{long}"),
        format!("{start}\r\nX-Long: {long}"),
        format!("{start}\r\n{many}"),
    ] {
        let mut conn = server.connect();
        let _ = conn.write_all(request.as_bytes());
        let answer = Fixture::read_all(conn);
        // The reset of a connection with unread input can hide the answer.
        assert!(
            answer.is_empty() || answer.starts_with("HTTP/1.1 431"),
            "{answer}"
        );
    }
    let mut conn = server.connect();
    let chunked = server.head(
        "POST",
        "/api/auth/login",
        "Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n",
    );
    conn.write_all(chunked.as_bytes()).unwrap();
    let _ = conn.write_all(long.as_bytes());
    let answer = Fixture::read_all(conn);
    assert!(answer.matches("HTTP/1.1").count() <= 1, "{answer}");
    server.assert_alive();
}

#[test]
fn an_unclear_body_length_ends_the_connection() {
    let mut server = Fixture::start("framing");
    let next = server.head("GET", "/api/health", "Connection: close\r\n");
    for headers in [
        "Content-Length: abc\r\n",
        "Content-Length: +5\r\n",
        "Content-Length: 5, 5\r\n",
        "Content-Length: 5\r\nContent-Length: 6\r\n",
        "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n",
        "Transfer-Encoding: identity\r\n",
        "Transfer-Encoding: gzip, chunked\r\n",
        "X-Folded: a\r\n Content-Length: 5\r\n",
    ] {
        let mut conn = server.connect();
        let request = server.head("POST", "/api/auth/login", headers) + &next;
        conn.write_all(request.as_bytes()).unwrap();
        let answer = Fixture::read_all(conn);
        assert!(
            answer.is_empty() || answer.starts_with("HTTP/1.1 400"),
            "{headers}: {answer}"
        );
        assert!(
            answer.matches("HTTP/1.1").count() <= 1,
            "{headers}: {answer}"
        );
    }

    // A refused upload does not read its body: the end is found, or the
    // connection ends, and the data is never a request.
    let mut conn = server.connect();
    let upload = server.head("POST", "/api/messages", "Transfer-Encoding: chunked\r\n");
    let body = format!("{:x}\r\n{next}\r\n0\r\n\r\n", next.len());
    conn.write_all((upload + &body + &next).as_bytes()).unwrap();
    let answer = Fixture::read_all(conn);
    assert_eq!(answer.matches("HTTP/1.1 200").count(), 1, "{answer}");
    assert_eq!(answer.matches("HTTP/1.1").count(), 2, "{answer}");
    server.assert_alive();
}

#[test]
fn an_unsupported_http_version_does_not_hold_a_connection() {
    let mut server = Fixture::start("version");
    let mut conn = server.connect();
    conn.write_all(b"GET /api/health HTTP/2.0\r\nHost: 127.0.0.1\r\n\r\n")
        .unwrap();
    let mut bytes = Vec::new();
    conn.read_to_end(&mut bytes)
        .expect("the server closes the connection");
    assert!(String::from_utf8_lossy(&bytes).contains(" 505 "));
    server.assert_alive();
}
