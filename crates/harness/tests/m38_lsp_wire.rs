//! Exercise the diagnostics-only protocol with a local stdio server.
#![cfg(target_os = "linux")]

use harness::fixture::DisposableRepo;
use harness::lsp::{diagnose, DiagnosticRow, LanguageOverride, LspSettings};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The wait budget a test runs with: the same 6 s the production default
/// uses. Tests that need a different budget pass it explicitly to
/// `diagnose`; no test touches the process-wide environment any more, so
/// tests run in parallel never race each other's timeouts.
const TEST_BUDGET: Duration = Duration::from_secs(6);

/// Python helpers shared by every fake server below: framed message I/O plus
/// progress, publication, error and log senders. Test-specific code is appended
/// after this prelude and reads the document URI from the `didOpen` it receives.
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

def progress(token, kind):
    send(dict(jsonrpc='2.0', method='$/progress',
              params=dict(token=token, value=dict(kind=kind))))

def publish(uri, diagnostics, version=1):
    send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics',
              params=dict(uri=uri, version=version, diagnostics=diagnostics)))

def fail(request_id, message):
    send(dict(jsonrpc='2.0', id=request_id,
              error=dict(code=-32603, message=message)))

def note(method):
    with open('log', 'a') as handle:
        handle.write(method + '\n')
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
        .set_override(&LanguageOverride {
            language: language.to_string(),
            command: Some(server.to_str().unwrap().to_string()),
            enabled: true,
        })
        .unwrap();
}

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

    let report = diagnose(&settings, &root, document, Some(text), TEST_BUDGET).unwrap();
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
    // or a wait long enough to see them. The delay is the script's own
    // default; nothing is set process-wide, so parallel tests cannot race it.
    let started = Instant::now();
    let report = diagnose(&settings, &root, document, None, Duration::from_secs(2)).unwrap();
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

/// P1a: the cache key must include the resolved executable. Pointing a language
/// at a different server binary must not be served by the already-cached
/// process for the previous binary.
#[test]
fn a_changed_executable_is_not_served_by_the_cached_server() {
    let repo = DisposableRepo::new("m38-lsp-p1a-exe");
    let root = repo.path("p1a");
    let document = "src/lib.rs";
    repo.write("p1a/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let settings = LspSettings::open_in_memory().unwrap();

    // Each fake server marks that it ran and then reports one diagnostic.
    let server_a = fake_server(
        &root,
        r#"
init = receive()
open('marker-a', 'w').write('a')
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
publish(uri, [dict(range=dict(start=dict(line=0, character=0), end=dict(line=0, character=1)),
                   severity=1, message='a', source='fixture')])
sys.stdin.buffer.read()
"#,
    );
    use_fake(&settings, "rust", &server_a);
    let first = diagnose(&settings, &root, document, None, TEST_BUDGET).unwrap();
    assert_eq!(first.status, "ok");
    assert!(root.join("marker-a").exists(), "the first server must run");
    assert!(!root.join("marker-b").exists());

    // Re-point rust at a different binary: the cached first server must not
    // answer this call.
    let server_b = root.join("fake-lsp-b");
    let mut script = String::from(WIRE_PRELUDE);
    script.push_str(
        r#"
init = receive()
open('marker-b', 'w').write('b')
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
publish(uri, [dict(range=dict(start=dict(line=0, character=0), end=dict(line=0, character=1)),
                   severity=1, message='b', source='fixture')])
sys.stdin.buffer.read()
"#,
    );
    fs::write(&server_b, script).unwrap();
    fs::set_permissions(&server_b, fs::Permissions::from_mode(0o700)).unwrap();
    use_fake(&settings, "rust", &server_b);
    let second = diagnose(&settings, &root, document, None, TEST_BUDGET).unwrap();

    assert_eq!(second.status, "ok");
    assert!(
        root.join("marker-b").exists(),
        "a changed executable must respawn, not reuse the cached server"
    );
    assert_eq!(
        second.diagnostics[0].message, "b",
        "the second call must be answered by the new executable"
    );
}

/// P1b: an edit must clear the previous version's diagnostics so a fixed error
/// is not reported as still present, and a publication for the OLD version
/// must never satisfy the wait for the new version. The fixture delivers the
/// old-version publication immediately after the didChange (no sleep) and the
/// edited version's clean result at its real version, so the only honest
/// result is the clean one.
#[test]
fn an_edit_clears_stale_diagnostics_so_a_fixed_error_is_not_reported() {
    let repo = DisposableRepo::new("m38-lsp-p1b");
    let root = repo.path("p1b");
    let document = "src/lib.rs";
    repo.write("p1b/src/lib.rs", "pub fn a() -> i32 { \"bad\" }\n");
    let server = fake_server(
        &root,
        r#"
init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
version = did['params']['textDocument']['version']
text = did['params']['textDocument'].get('text', '')
if '"bad"' in text:
    # The broken version reports a real error.
    publish(uri, [dict(range=dict(start=dict(line=0, character=0), end=dict(line=0, character=1)),
                       severity=1, message='bad-error', source='fixture')])
    change = receive()  # didChange for the fixed version
    version = change['params']['textDocument']['version']
    # A publication for the OLD version that was already in flight when the edit
    # landed: it arrives immediately after the didChange and must be ignored, not
    # recorded as the edited document's result.
    publish(uri, [dict(range=dict(start=dict(line=0, character=0), end=dict(line=0, character=1)),
                       severity=1, message='stale-old-version', source='fixture')], version - 1)
    # The server's fresh analysis of the edited version finishes shortly after,
    # published at its real version right after its completed check. Nothing
    # sleeps between the didChange and the first post-edit publication.
    time.sleep(0.5)
    progress('rust-analyzer/flycheck/9', 'begin')
    progress('rust-analyzer/flycheck/9', 'end')
    publish(uri, [], version)
else:
    # A fresh server -- the cached one was evicted between the two calls --
    # opened straight onto the fixed version. Its startup check is the only
    # analysis that ever runs for it, and its clean result is the only
    # result; the stale error of the old version cannot reappear.
    progress('rust-analyzer/flycheck/9', 'begin')
    progress('rust-analyzer/flycheck/9', 'end')
    publish(uri, [], version)
sys.stdin.buffer.read()
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);
    // Bounded wait: long enough for the staged post-edit publication even
    // when a slow host delays the fake server, short enough that the wait is
    // still a proof the stale row cannot satisfy.
    let budget = Duration::from_secs(4);

    let broken = diagnose(
        &settings,
        &root,
        document,
        Some("pub fn a() -> i32 { \"bad\" }\n"),
        budget,
    )
    .unwrap();
    assert_eq!(broken.status, "ok");
    assert_eq!(broken.diagnostics[0].message, "bad-error");

    // Fix the error and re-run: neither the stale error of the broken version
    // nor a late publication for the old version may be reported.
    let fixed = diagnose(
        &settings,
        &root,
        document,
        Some("pub fn a() -> i32 { 1 }\n"),
        budget,
    )
    .unwrap();
    assert_eq!(
        fixed.status, "ok",
        "the fixed version must be answered, not the stale error"
    );
    assert!(
        fixed.diagnostics.is_empty(),
        "a fixed file must not still show the previous error: {:?}",
        fixed.diagnostics
    );
}

/// P1c: two overlapping flycheck checks must not cross-complete. The first
/// check ending while the second still runs must not make an empty publication
/// read clean.
#[test]
fn overlapping_flycheck_checks_do_not_cross_complete() {
    let repo = DisposableRepo::new("m38-lsp-p1c");
    let root = repo.path("p1c");
    let document = "src/lib.rs";
    repo.write("p1c/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let server = fake_server(
        &root,
        r#"
init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
# Two checks overlap; the first ends while the second still runs.
progress('rust-analyzer/flycheck/1', 'begin')
progress('rust-analyzer/flycheck/2', 'begin')
publish(uri, [])
time.sleep(0.3)
progress('rust-analyzer/flycheck/1', 'end')
# The second check ends only after the (short) diagnostic budget has expired.
time.sleep(float(os.environ.get('P1C_DELAY', '2')))
progress('rust-analyzer/flycheck/2', 'end')
publish(uri, [])
sys.stdin.buffer.read()
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);
    // The script's own default paces the second check (2 s); the wait budget
    // is passed per call, so no process-wide setting can race it.
    let report = diagnose(&settings, &root, document, None, Duration::from_secs(1)).unwrap();
    assert_eq!(
        report.status,
        "pending",
        "the still-running second check must keep an empty publication honest: {}",
        harness::lsp::render_report(&report)
    );
}

/// P1c + round-4 P2: a flycheck that began before an edit must not certify
/// the edited version's early empty publication -- only a check that began
/// at or after the edit can vouch for it -- and a check-on-save server must
/// still reach a result for the edited file: the didSave that follows the
/// didChange starts the new check, so the edited document finally reaches
/// ok instead of staying pending across every retry.
#[test]
fn a_check_begun_before_an_edit_cannot_certify_the_edited_file() {
    let repo = DisposableRepo::new("m38-lsp-p1c-pre");
    let root = repo.path("p1c-pre");
    let document = "src/lib.rs";
    repo.write("p1c-pre/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let server = fake_server(
        &root,
        r#"
init = receive()
# Like rust-analyzer 1.99.1: checks on save, no saved text requested.
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities=dict(
    textDocumentSync=dict(save=dict())))))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
version = did['params']['textDocument']['version']
text = did['params']['textDocument'].get('text', '')
if '{ 1 }' in text:
    # A check begins for the original version and reports a real error.
    progress('rust-analyzer/flycheck/1', 'begin')
    publish(uri, [dict(range=dict(start=dict(line=0, character=0), end=dict(line=0, character=1)),
                       severity=1, message='bad-error', source='fixture')])
    change = receive()  # didChange for the edited version
    # The pre-edit check ends only AFTER the edit, and an end for an unknown
    # token arrives: neither may vouch for the edited version.
    progress('rust-analyzer/flycheck/1', 'end')
    progress('rust-analyzer/flycheck/never-begun', 'end')
    # An early empty publication for the edited version, before any new check.
    publish(uri, [], change['params']['textDocument']['version'])
    save = receive()  # didSave: the client reports the change as saved
    # The save starts the new check for the edited version -- but only after
    # the first, short wait has already returned pending.
    time.sleep(3)
    progress('rust-analyzer/flycheck/2', 'begin')
    progress('rust-analyzer/flycheck/2', 'end')
    publish(uri, [], change['params']['textDocument']['version'])
else:
    # A fresh server -- the cached one was evicted between the two calls --
    # opened straight onto the edited version. The early empty publication
    # is certified by no completed check; the only check that ever runs is
    # the delayed one below, and its clean result is the only result.
    publish(uri, [], version)
    time.sleep(2)
    progress('rust-analyzer/flycheck/2', 'begin')
    progress('rust-analyzer/flycheck/2', 'end')
    publish(uri, [], version)
sys.stdin.buffer.read()
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);

    let broken = diagnose(
        &settings,
        &root,
        document,
        Some("pub fn a() -> i32 { 1 }\n"),
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(broken.status, "ok");
    assert_eq!(broken.diagnostics[0].message, "bad-error");

    // The edited call sends didChange and its didSave. The save-triggered
    // check takes 3 s, longer than this budget: the honest first response
    // is pending, because the early empty publication is certified by no
    // check that began after the edit.
    let first = diagnose(
        &settings,
        &root,
        document,
        Some("pub fn a() -> i32 { 2 }\n"),
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(
        first.status,
        "pending",
        "a check that began before the edit must not certify the edited file: {}",
        harness::lsp::render_report(&first)
    );

    // The save-triggered check completes in the background. An unchanged
    // retry reaches the result that check published: the edited document
    // finally reaches ok, instead of staying pending across every retry.
    // The budget covers a slow fake server under parallel load; the wait
    // ends as soon as the completed check's publication arrives.
    let edited = diagnose(
        &settings,
        &root,
        document,
        Some("pub fn a() -> i32 { 2 }\n"),
        Duration::from_secs(8),
    )
    .unwrap();
    assert_eq!(
        edited.status,
        "ok",
        "a check-on-save server must reach a result for the edited file: {}",
        harness::lsp::render_report(&edited)
    );
    assert!(edited.diagnostics.is_empty());
}

/// P2a: a server that never emits flycheck progress (TypeScript, Python, ...)
/// publishing a clean empty set is a result, not "still indexing" forever.
#[test]
fn a_non_rust_server_clean_empty_publication_reads_clean() {
    let repo = DisposableRepo::new("m38-lsp-p2a");
    let root = repo.path("p2a");
    let document = "src/app.ts";
    repo.write("p2a/src/app.ts", "export const a: number = 1;\n");
    let server = fake_server(
        &root,
        r#"
init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
# A clean result: an empty publication, with no flycheck token ever sent.
publish(uri, [])
sys.stdin.buffer.read()
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "typescript", &server);

    let report = diagnose(&settings, &root, document, None, Duration::from_secs(1)).unwrap();
    assert_eq!(
        report.status,
        "ok",
        "a non-flycheck server's clean empty result must not read as pending: {}",
        harness::lsp::render_report(&report)
    );
    assert!(report.diagnostics.is_empty());
    assert!(report.hint.is_none());
}

/// P2b: a cached server that died after its early empty publication must be
/// detected on an unchanged retry and replaced, not waited on forever.
#[test]
fn a_dead_server_is_detected_on_an_unchanged_retry() {
    let repo = DisposableRepo::new("m38-lsp-p2b");
    let root = repo.path("p2b");
    let document = "src/lib.rs";
    repo.write("p2b/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let server = fake_server(
        &root,
        r#"
# First run: publish an early empty set, then die (crash).
# Second run: a clean, completed analysis.
n = 0
if os.path.exists('runs'):
    n = int(open('runs').read())
open('runs', 'w').write(str(n + 1))
init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
if n == 0:
    publish(uri, [])
    time.sleep(0.2)
    os._exit(0)
progress('rust-analyzer/flycheck/1', 'begin')
progress('rust-analyzer/flycheck/1', 'end')
publish(uri, [])
sys.stdin.buffer.read()
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);

    // The first call crashes after an early empty publication: pending.
    let first = diagnose(&settings, &root, document, None, Duration::from_secs(1)).unwrap();
    assert_eq!(first.status, "pending");

    // The server is dead now. An unchanged retry must detect it and respawn a
    // healthy server rather than waiting on the corpse forever. The budget
    // covers a slow replacement start under parallel load; the first call
    // stays short because its pending state does not depend on the budget.
    let second = diagnose(&settings, &root, document, None, Duration::from_secs(3)).unwrap();
    assert_eq!(
        second.status,
        "ok",
        "a dead cached server must be replaced on an unchanged retry: {}",
        harness::lsp::render_report(&second)
    );
    assert!(second.diagnostics.is_empty());
}

/// P2c: a server that fails initialize must not stay cached; the next call must
/// never send didOpen to a half-initialized process.
#[test]
fn an_init_failure_does_not_leave_a_cached_half_initialized_server() {
    let repo = DisposableRepo::new("m38-lsp-p2c");
    let root = repo.path("p2c");
    let document = "src/lib.rs";
    repo.write("p2c/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let server = fake_server(
        &root,
        r#"
init = receive()
note('initialize')
fail(init['id'], 'init failed')
# Stay alive so a reuse would be observable; log any further client message.
while True:
    msg = receive()
    note(msg.get('method', 'response'))
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);

    let first = diagnose(&settings, &root, document, None, Duration::from_secs(1));
    assert!(
        first.is_err(),
        "a failed initialize must surface as an error"
    );
    let _second = diagnose(&settings, &root, document, None, Duration::from_secs(1));

    let log = fs::read_to_string(root.join("log")).unwrap_or_default();
    assert!(
        !log.contains("didOpen"),
        "a half-initialized server must never receive didOpen: {log}"
    );
}

/// Round-4 P1: a first open whose text differs from what is on disk is an
/// edit in everything but name. A workspace check that already completed
/// for the disk content must not certify the override: the generation moves
/// on exactly as with didChange, so the override's early empty publication
/// stays pending instead of reading clean.
#[test]
fn a_text_override_is_not_certified_by_a_completed_disk_check() {
    let repo = DisposableRepo::new("m38-lsp-p1-override");
    let root = repo.path("p1o");
    let document = "src/lib.rs";
    repo.write("p1o/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let server = fake_server(
        &root,
        r#"
# The workspace check for the disk content completes before anything is
# opened: it analysed "pub fn a() -> i32 { 1 }", not the override. Staged
# before the handshake response, so the client has recorded it before any
# didOpen: deterministic, not a race.
progress('rust-analyzer/flycheck/1', 'begin')
progress('rust-analyzer/flycheck/1', 'end')
init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()  # didOpen carries the override text, which differs from disk
uri = did['params']['textDocument']['uri']
# The server's early empty publication for the override: not a result,
# because no check has run for the override's content.
publish(uri, [])
sys.stdin.buffer.read()
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);

    let report = diagnose(
        &settings,
        &root,
        document,
        Some("pub fn a() -> i32 { 2 }\n"),
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(
        report.status,
        "pending",
        "a completed disk check must not certify a text override: {}",
        harness::lsp::render_report(&report)
    );
}

/// Round-4 P2: a first open that matches the disk keeps diagnostics the
/// server already published for that URI. A workspace check can publish
/// errors for files the server has not seen opened, and for an unedited
/// file that publication is the only analysis that ever runs; discarding
/// it on open loses the result and every retry stays pending.
#[test]
fn a_first_open_keeps_published_workspace_diagnostics() {
    let repo = DisposableRepo::new("m38-lsp-p2-keep");
    let root = repo.path("p2k");
    let document = "src/lib.rs";
    repo.write("p2k/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    // The document URI exactly as the client will send it.
    let uri = format!("file://{}", root.join(document).display());
    let server = root.join("keep-lsp");
    let script = format!(
        r#"#!/usr/bin/python3
import json, os, sys, time

def receive():
    header = sys.stdin.buffer.readline()
    name, length = header.split(b':', 1)
    assert name == b'Content-Length'
    assert sys.stdin.buffer.readline() == b'\r\n'
    return json.loads(sys.stdin.buffer.read(int(length)))

def send(message):
    body = json.dumps(message).encode()
    sys.stdout.buffer.write(f'Content-Length: {{len(body)}}\r\n\r\n'.encode() + body)
    sys.stdout.buffer.flush()

init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={{}})))
receive()
# The workspace check publishes an error for the not-yet-opened file (no
# version: it predates any open) and does not repeat it on open.
send(dict(jsonrpc='2.0', method='$/progress',
          params=dict(token='rust-analyzer/flycheck/1', value=dict(kind='begin'))))
send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics', params=dict(
    uri={uri}, diagnostics=[
        dict(range=dict(start=dict(line=0, character=0), end=dict(line=0, character=1)),
             severity=1, message='workspace-error', source='fixture')])))
did = receive()  # didOpen of the unchanged file
assert did['method'] == 'textDocument/didOpen'
sys.stdin.buffer.read()
"#,
        uri = json!(uri),
    );
    fs::write(&server, script).unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);

    let report = diagnose(&settings, &root, document, None, Duration::from_secs(1)).unwrap();
    assert_eq!(
        report.status,
        "ok",
        "an unchanged first open must keep the server's published diagnostics: {}",
        harness::lsp::render_report(&report)
    );
    assert_eq!(report.diagnostics.len(), 1);
    assert_eq!(report.diagnostics[0].message, "workspace-error");
}

/// P2: two concurrent cold calls for the same key must share one server.
/// The second caller waits for the first caller's handshake instead of
/// launching a second indexer for the same workspace; the launch marker
/// counts every server the fake script runs.
#[test]
fn concurrent_cold_calls_share_one_server() {
    let repo = DisposableRepo::new("m38-lsp-p2-share");
    let root = repo.path("p2s");
    let document = "src/lib.rs";
    repo.write("p2s/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let server = fake_server(
        &root,
        r#"
init = receive()
# Every launch marks itself, before the handshake can complete.
with open('launches', 'a') as handle:
    handle.write('launch\n')
# Hold the handshake open so the second caller arrives while it is in flight.
time.sleep(0.5)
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
        let handles: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| diagnose(&settings, &root, document, None, budget).unwrap()))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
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

/// Round-4 P2: two callers that observed the same dead cached child must
/// not remove each other's replacement. Each evicts the slot it observed --
/// by identity, never by key alone -- so exactly one replacement server is
/// launched for the pair instead of parallel indexers. The second caller is
/// held until the replacement's handshake is in flight: that is the slot an
/// unconditional key removal would destroy.
#[test]
fn concurrent_callers_do_not_evict_each_others_replacement_server() {
    let repo = DisposableRepo::new("m38-lsp-p2-evict");
    let root = repo.path("p2e");
    let document = "src/lib.rs";
    repo.write("p2e/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let server = fake_server(
        &root,
        r#"
init = receive()
# Every launch marks itself, before the handshake can complete.
with open('launches', 'a') as handle:
    handle.write('launch\n')
n = 0
if os.path.exists('runs'):
    n = int(open('runs').read())
open('runs', 'w').write(str(n + 1))
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
if n == 0:
    # The original server: an early empty set, then it dies.
    publish(uri, [])
    time.sleep(0.2)
    os._exit(0)
# The replacement: a slow handshake, then a clean completed analysis.
time.sleep(0.5)
progress('rust-analyzer/flycheck/1', 'begin')
progress('rust-analyzer/flycheck/1', 'end')
publish(uri, [])
sys.stdin.buffer.read()
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);

    // The first call opens the document; the server publishes an early empty
    // set and dies. The call returns pending -- the early empty set is not a
    // result -- and the dead server stays cached for the next calls to find.
    let first = diagnose(&settings, &root, document, None, Duration::from_secs(1)).unwrap();
    assert_eq!(first.status, "pending");
    std::thread::sleep(Duration::from_millis(300));

    // Both callers now observe the same dead cached child. The second caller
    // waits until the replacement's launch is marked: by then the replacement
    // slot is in flight, exactly the slot an unconditional removal would
    // destroy. Both callers then recover from the one replacement.
    let reports = std::thread::scope(|scope| {
        let first_handle = scope
            .spawn(|| diagnose(&settings, &root, document, None, Duration::from_secs(5)).unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("launches").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let second_handle = scope
            .spawn(|| diagnose(&settings, &root, document, None, Duration::from_secs(5)).unwrap());
        vec![first_handle.join().unwrap(), second_handle.join().unwrap()]
    });
    for report in &reports {
        assert_eq!(
            report.status,
            "ok",
            "both callers must recover from the dead server: {}",
            harness::lsp::render_report(report)
        );
        assert!(report.diagnostics.is_empty());
    }
    let launches = fs::read_to_string(root.join("launches")).unwrap_or_default();
    assert_eq!(
        launches.lines().count(),
        2,
        "recovery must launch exactly one replacement server, got {} launches: {launches}",
        launches.lines().count()
    );
}
