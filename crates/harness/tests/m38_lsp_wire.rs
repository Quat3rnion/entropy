//! Exercise the diagnostics-only protocol with a local stdio server.
#![cfg(target_os = "linux")]

use harness::fixture::DisposableRepo;
use harness::lsp::{diagnose, DiagnosticRow, LanguageOverride, LspSettings};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;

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
            {"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {
                "processId": null,
                "capabilities": {"textDocument": {"synchronization": {"didSave": false}}},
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
