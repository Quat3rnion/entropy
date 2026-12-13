//! The cold-call sharing scenario, isolated in its own test target.
//!
//! The server slot cache is process-wide and capped at four slots. While
//! this scenario shared a binary with the other m38 wire tests, a test that
//! filled the cache could evict the first caller's idle server while the
//! second caller was still waiting for its thread to run, and the delayed
//! caller then cold-launched a second server. With one test per binary no
//! other caller can apply cache pressure to the slot, and the fake server
//! holds the handshake open until the test has started both callers, so the
//! overlap is staged deterministically instead of by a sleep.
#![cfg(target_os = "linux")]

use harness::fixture::DisposableRepo;
use harness::lsp::{diagnose, LspSettings};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long the test waits for the first server to hold its handshake open.
/// The wait is orchestration, not the diagnostic budget: a server that never
/// starts must fail the test with a clear message, not hang it.
const HELD_TIMEOUT: Duration = Duration::from_secs(30);

/// Python helpers shared by the fake servers, copied from m38_lsp_wire.rs:
/// framed message I/O plus a publication sender.
const WIRE_PRELUDE: &str = r#"#!/usr/bin/python3
import json, os, sys, time

def receive():
    header = sys.stdin.buffer.readline()
    name, length = header.split(b':', 1)
    assert name == b'Content-Length'
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(int(length)))

def send(message):
    body = json.dumps(message, ensure_ascii=False).encode()
    sys.stdout.buffer.write(f'Content-Length: {len(body)}\r\n\r\n'.encode() + body)
    sys.stdout.buffer.flush()

def publish(uri, diagnostics, version=1):
    send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics',
              params=dict(uri=uri, version=version, diagnostics=diagnostics)))
"#;

/// Write an executable fake LSP server (prelude plus test-specific code) into
/// the workspace and return its path.
fn fake_server(root: &Path, code: &str) -> PathBuf {
    let server = root.join("fake-lsp");
    let mut script = String::from(WIRE_PRELUDE);
    script.push_str(code);
    fs::write(&server, script).unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700)).unwrap();
    server
}

/// Point a language at the fake server.
fn use_fake(settings: &LspSettings, language: &str, server: &Path) {
    settings
        .set_override(&harness::lsp::LanguageOverride {
            language: language.to_string(),
            command: Some(server.to_str().unwrap().to_string()),
            enabled: true,
        })
        .unwrap();
}

/// P2: two concurrent cold calls for the same key must share one server.
/// The second caller waits for the first caller's handshake instead of
/// launching a second indexer for the same workspace; the launch marker
/// counts every server the fake script runs.
#[test]
fn concurrent_cold_calls_share_one_server() {
    let repo = DisposableRepo::new("m38-lsp-cold-share");
    let root = repo.path("cs");
    let document = "src/lib.rs";
    repo.write("cs/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let server = fake_server(
        &root,
        r#"
init = receive()
# Every launch marks itself, before the handshake can complete.
with open('launches', 'a') as handle:
    handle.write('launch\n')
# Hold the handshake open until the test has started both callers: the
# overlap is staged by the test, not by a sleep.
open('held', 'w').close()
while not os.path.exists('release'):
    time.sleep(0.01)
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
publish(uri, [dict(range=dict(start=dict(line=0, character=0), end=dict(line=0, character=1)),
                   severity=1, message='x', source='fixture')])
sys.stdin.buffer.read()
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);
    // The budget is passed per call: a process-wide setting set by another
    // test in the same binary cannot change it.
    let budget = Duration::from_secs(5);

    let reports = std::thread::scope(|scope| {
        let first = scope.spawn(|| diagnose(&settings, &root, document, None, budget).unwrap());
        // Wait until the first caller's handshake is in flight, so the second
        // caller deterministically arrives at a slot that is initializing.
        let deadline = Instant::now() + HELD_TIMEOUT;
        while !root.join("held").exists() {
            assert!(
                Instant::now() < deadline,
                "the first server never held its handshake open"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let second = scope.spawn(|| diagnose(&settings, &root, document, None, budget).unwrap());
        // A bounded grace for the second caller to attach to the in-flight
        // handshake. If scheduling still delays it past the release, it
        // reuses the ready server from the cache: still exactly one launch.
        std::thread::sleep(Duration::from_millis(250));
        fs::write(root.join("release"), "").unwrap();
        vec![first.join().unwrap(), second.join().unwrap()]
    });
    for report in &reports {
        assert_eq!(
            report.status,
            "ok",
            "every concurrent caller must get a result: {}",
            harness::lsp::render_report(report)
        );
        assert_eq!(report.diagnostics.len(), 1);
        assert_eq!(report.diagnostics[0].message, "x");
    }
    let launches = fs::read_to_string(root.join("launches")).unwrap_or_default();
    assert_eq!(
        launches.lines().count(),
        1,
        "concurrent cold calls must share one server, got {} launches: {launches}",
        launches.lines().count()
    );
}
