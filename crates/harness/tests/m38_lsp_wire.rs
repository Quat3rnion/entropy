//! Exercise the diagnostics-only protocol with a local stdio server.
#![cfg(target_os = "linux")]

use harness::fixture::DisposableRepo;
use harness::lsp::{diagnose, DiagnosticRow, LanguageOverride, LspSettings};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

#[test]
fn diagnostics_use_encoded_file_uris_and_preserve_wire_defaults() {
    let repo = DisposableRepo::new("m38-lsp-wire");
    let root = repo.path("workspace é #?%");
    let document = "src/café #?%.rs";
    let text = "// unsaved café\n";
    repo.write("workspace é #?%/src/café #?%.rs", "// on disk\n");
    let root_uri = format!(
        "file://{}/workspace%20%C3%A9%20%23%3F%25",
        repo.root.display()
    );
    let uri = format!("{root_uri}/src/caf%C3%A9%20%23%3F%25.rs");

    let server = root.join("fake-lsp");
    let script = format!(
        r#"#!/usr/bin/python3
import json
import sys
from pathlib import Path

def receive():
    header = sys.stdin.buffer.readline()
    name, length = header.split(b':', 1)
    assert name == b'Content-Length'
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(int(length)))

def send(message):
    body = json.dumps(message, ensure_ascii=False).encode()
    sys.stdout.buffer.write(f'Content-Length: {{len(body)}}\r\n\r\n'.encode() + body)
    sys.stdout.buffer.flush()

init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={{}})))
messages = [init, receive(), receive()]
Path('wire.json').write_text(json.dumps(messages))
send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics', params=dict(
    uri={uri}, version=1, diagnostics=[
        dict(range=dict(start=dict(line=2, character=7), end=dict(line=2, character=8)),
             severity=1, message='bad café', source='fixture', code='E1'),
        dict(severity=2, message='warning'),
        dict(severity=3, message='info'),
        dict(severity=4, message='hint'),
        dict(severity=17, message='unknown'),
        dict(message=17, source=17),
    ])))
sys.stdin.buffer.read()
"#,
        uri = json!(uri),
    );
    fs::write(&server, script).unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = LspSettings::open_in_memory().unwrap();
    settings
        .set_override(&LanguageOverride {
            language: "rust".into(),
            command: Some(server.to_str().unwrap().into()),
            enabled: true,
        })
        .unwrap();

    let report = diagnose(&settings, &root, document, Some(text)).unwrap();
    let messages: Value =
        serde_json::from_slice(&fs::read(root.join("wire.json")).unwrap()).unwrap();
    assert_eq!(
        messages,
        json!([
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "processId": null,
                "capabilities": {
                    "textDocument": {"synchronization": {"didSave": false}},
                    "window": {"workDoneProgress": true},
                },
                "workspaceFolders": [{"uri": root_uri, "name": "workspace é #?%"}],
                "rootUri": root_uri,
            }},
            {"jsonrpc": "2.0", "method": "initialized", "params": {}},
            {"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
                "textDocument": {"uri": uri, "languageId": "rust", "version": 1, "text": text},
            }},
        ])
    );
    assert_eq!(report.path, document);
    assert_eq!(report.status, "ok");
    assert_eq!(report.hint, None);
    assert_eq!(report.error, None);
    let path = root.join(document).display().to_string();
    let expected = [
        (2, 7, "error", "bad café", Some("fixture")),
        (0, 0, "warning", "warning", None),
        (0, 0, "info", "info", None),
        (0, 0, "hint", "hint", None),
        (0, 0, "unspecified", "unknown", None),
        (0, 0, "unspecified", "", None),
    ]
    .map(|(line, column, severity, message, source)| DiagnosticRow {
        path: path.clone(),
        line,
        column,
        severity: severity.into(),
        message: message.into(),
        source: source.map(str::to_owned),
    });
    assert_eq!(report.diagnostics, expected);
}

/// A slow host: rust-analyzer publishes an empty set on open and finishes its
/// first analysis seconds later. The tool must never call that state "no
/// diagnostics reported"; it must wait for completion or say it is still
/// indexing.
#[test]
fn a_slow_server_reports_still_indexing_never_a_false_clean() {
    let repo = DisposableRepo::new("m38-lsp-slow");
    let root = repo.path("slow");
    let document = "src/slow.rs";
    repo.write("slow/src/slow.rs", "// still checking\n");

    let server = root.join("slow-lsp");
    let script = r#"#!/usr/bin/python3
import json, os, sys, time

def receive():
    header = sys.stdin.buffer.readline()
    name, length = header.split(b':', 1)
    assert name == b'Content-Length'
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(int(length)))

def send(message):
    body = json.dumps(message).encode()
    sys.stdout.buffer.write(f'Content-Length: {len(body)}\r\n\r\n'.encode() + body)
    sys.stdout.buffer.flush()

init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
# The early empty publication rust-analyzer sends before its first check.
send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics',
          params=dict(uri=uri, version=1, diagnostics=[])))
time.sleep(float(os.environ.get('SLOW_LSP_DELAY', '12')))
send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics',
          params=dict(uri=uri, version=1, diagnostics=[
              dict(range=dict(start=dict(line=0, character=3), end=dict(line=0, character=4)),
                   severity=1, message='slow but real', source='fixture')])))
sys.stdin.buffer.read()
"#;
    fs::write(&server, script).unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = LspSettings::open_in_memory().unwrap();
    settings
        .set_override(&LanguageOverride {
            language: "rust".into(),
            command: Some(server.to_str().unwrap().into()),
            enabled: true,
        })
        .unwrap();

    // A short, explicit budget: the slow server's real diagnostics arrive at
    // 12 s, far outside it, so the only honest answers are "still indexing"
    // or a wait long enough to see them.
    std::env::set_var("ENTROPY_LSP_DIAGNOSTIC_TIMEOUT_SECS", "2");
    std::env::set_var("SLOW_LSP_DELAY", "12");
    let started = Instant::now();
    let report = diagnose(&settings, &root, document, None).unwrap();
    let elapsed = started.elapsed();

    let rendered = harness::lsp::render_report(&report);
    assert!(
        !(report.status == "ok" && report.diagnostics.is_empty()),
        "an unfinished analysis must never read as clean: {rendered}"
    );
    if report.status == "pending" {
        let hint = report.hint.as_deref().unwrap_or("");
        assert!(
            hint.contains("still indexing"),
            "a pending report must say so honestly: {rendered}"
        );
        assert!(
            !rendered.contains("no diagnostics reported"),
            "pending must not render as clean: {rendered}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "the honest state must not wait for the slow publish: {elapsed:?}"
        );
    } else {
        // The tool chose to wait past the budget and deliver the truth.
        assert!(
            !report.diagnostics.is_empty(),
            "waiting must end in real diagnostics, not an empty set: {rendered}"
        );
    }
}
