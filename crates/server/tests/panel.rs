use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpStream},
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
    fn start(name: &str, serve_web: bool, local: bool) -> Self {
        let root =
            std::env::temp_dir().join(format!("entropy-panel-{}-{name}", std::process::id()));
        fs::create_dir_all(root.join("web/assets")).unwrap();
        harness::controller::Controller::seed_fixture_catalog(&root.join("state")).unwrap();
        fs::write(root.join("web/index.html"), "<title>Fixture</title>").unwrap();
        fs::write(root.join("web/assets/index-Abc12345.js"), "export {};").unwrap();
        fs::write(root.join("private.txt"), "secret outside the panel").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("private.txt"), root.join("web/link.txt")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_entropy-server"));
        command
            .env("ENTROPY_STATE_DIR", root.join("state"))
            .env("ENTROPY_LISTEN", "127.0.0.1:0")
            .env("ENTROPY_REQUIRE_AUTH", "0")
            .env("ENTROPY_LOCAL_APP", if local { "1" } else { "0" })
            .env("ENTROPY_MODELS_DEV_URL", "http://127.0.0.1:0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if serve_web {
            command.env("ENTROPY_WEB_DIR", root.join("web"));
        } else {
            command.env_remove("ENTROPY_WEB_DIR");
        }
        let mut server = command.spawn().unwrap();
        let mut output = BufReader::new(server.stdout.take().unwrap());
        let mut first = String::new();
        output.read_line(&mut first).unwrap();
        let port = first
            .split_ascii_whitespace()
            .nth(4)
            .and_then(|addr| addr.strip_prefix("127.0.0.1:"))
            .and_then(|port| port.parse().ok())
            .unwrap_or(0);
        if local {
            assert!(output
                .lines()
                .map_while(Result::ok)
                .any(|line| line == "entropy controller ready"));
        }
        Self { root, server, port }
    }

    fn get(&self, path: &str) -> String {
        self.request("GET", path, &format!("127.0.0.1:{}", self.port), "")
    }

    fn request(&self, method: &str, path: &str, host: &str, headers: &str) -> String {
        assert_ne!(self.port, 0, "controller did not report its bound port");
        let mut conn = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        conn.set_read_timeout(Some(std::time::Duration::from_secs(60)))
            .unwrap();
        write!(
            conn,
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAccept: text/html\r\nConnection: close\r\n{headers}\r\n",
        )
        .unwrap();
        let mut result = String::new();
        conn.read_to_string(&mut result).unwrap();
        result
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
fn opt_in_serves_the_panel_without_shadowing_the_api() {
    let panel = Fixture::start("panel", true, false);
    for path in ["/", "/board/card-1?tab=chat"] {
        let response = panel.get(path);
        assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
        assert!(response.contains("Content-Type: text/html"));
        assert!(response.contains("Cache-Control: no-cache"));
        assert!(response.ends_with("<title>Fixture</title>"));
    }
    let asset = panel.get("/assets/index-Abc12345.js");
    assert!(asset.contains("Content-Type: text/javascript"));
    assert!(asset.contains("Cache-Control: public, max-age=31536000, immutable"));
    let head = panel.request("HEAD", "/", &format!("127.0.0.1:{}", panel.port), "");
    assert!(head.contains("Content-Type: text/html"));
    assert!(!head.contains("<title>Fixture</title>"));

    let health = panel.get("/api/health");
    assert!(health.starts_with("HTTP/1.1 200 "));
    assert!(health.contains("Content-Type: application/json"));
    assert!(health.contains(r#""status":"ok""#));
    assert!(health.contains(r#""sandbox_warmup":"#));
    let missing_api = panel.get("/api/no-such-route");
    assert!(missing_api.starts_with("HTTP/1.1 404 "));
    assert!(missing_api.contains("Content-Type: application/json"));

    for path in [
        "/../private.txt",
        "/%2e%2e/private.txt",
        "/%2e%2e%2fprivate.txt",
        "/assets/%5c..%5cprivate.txt",
        "/link.txt",
        "/assets/missing.js",
    ] {
        let response = panel.get(path);
        assert!(
            response.starts_with("HTTP/1.1 400 ") || response.starts_with("HTTP/1.1 404 "),
            "{path}: {response}"
        );
        assert!(!response.contains("secret outside the panel"));
    }
}

#[test]
fn panel_documents_refuse_frame_navigation_and_embedding() {
    let panel = Fixture::start("frame-policy", true, false);
    for path in ["/", "/board/card-1", "/index.html"] {
        let response = panel.get(path);
        assert!(
            response.contains("Content-Security-Policy: frame-src 'none'; frame-ancestors 'none'"),
            "{path}: {response}"
        );
    }
    let asset = panel.get("/assets/index-Abc12345.js");
    assert!(!asset.contains("Content-Security-Policy"), "{asset}");
}

#[test]
fn api_only_remains_the_default() {
    let api = Fixture::start("api-only", false, false);
    assert!(api.get("/").starts_with("HTTP/1.1 404 "));
    assert!(api.get("/api/health").starts_with("HTTP/1.1 200 "));
}

#[test]
fn bundled_controller_requires_same_origin_and_stops_when_parent_pipe_closes() {
    let mut local = Fixture::start("bundled", true, true);
    let hostname = format!("127.0.0.1:{}", local.port);
    assert!(local.get("/api/health").starts_with("HTTP/1.1 200 "));
    assert!(local.get("/api/projects").starts_with("HTTP/1.1 401 "));
    assert!(local
        .request("GET", "/api/health", "elsewhere.example", "")
        .starts_with("HTTP/1.1 403 "));
    assert!(local
        .request(
            "GET",
            "/api/health",
            &hostname,
            "Origin: http://elsewhere.example\r\n"
        )
        .starts_with("HTTP/1.1 403 "));
    drop(local.server.stdin.take());
    for _ in 0..3000 {
        if let Some(status) = local.server.try_wait().unwrap() {
            assert!(status.success());
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("bundled controller did not exit on EOF");
}
