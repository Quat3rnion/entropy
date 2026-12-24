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
/// The wait for a result that must arrive. The call returns when it does, so a
/// passing test does not wait longer on a busy host.
const OK_BUDGET: Duration = Duration::from_secs(30);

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
    repo.write("p1b/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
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
        OK_BUDGET,
    )
    .unwrap();
    assert_eq!(broken.status, "ok");
    assert_eq!(broken.diagnostics[0].message, "bad-error");

    // The edit lands on disk, like a real edit: the text the caller passes
    // matches the disk, so the didSave the change path sends is valid and
    // the save-triggered check still runs. (A caller-supplied text that
    // differs from the disk suppresses didSave -- round-5 P1b: a save would
    // start a disk analysis that cannot certify the override.)
    repo.write("p1c-pre/src/lib.rs", "pub fn a() -> i32 { 2 }\n");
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

    let report = diagnose(&settings, &root, document, None, OK_BUDGET).unwrap();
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
    let second = diagnose(&settings, &root, document, None, OK_BUDGET).unwrap();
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

#[test]
fn another_files_disk_check_does_not_certify_an_unsaved_override() {
    let repo = DisposableRepo::new("m38-cross-file-check");
    let root = repo.path("workspace");
    repo.write("workspace/a.rs", "fn a() {}");
    repo.write("workspace/b.rs", "fn b() {}");
    let server = fake_server(
        &root,
        r#"
init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
while True:
    doc = receive()['params']['textDocument']
    if doc['uri'].endswith('/b.rs'):
        progress('rust-analyzer/flycheck/b', 'begin')
        progress('rust-analyzer/flycheck/b', 'end')
    publish(doc['uri'], [])
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);
    let check_a = || {
        diagnose(
            &settings,
            &root,
            "a.rs",
            Some("fn broken("),
            Duration::from_millis(200),
        )
        .unwrap()
        .status
    };
    assert_eq!(check_a(), "pending");
    assert_eq!(
        diagnose(&settings, &root, "b.rs", None, TEST_BUDGET)
            .unwrap()
            .status,
        "ok"
    );
    assert_eq!(
        check_a(),
        "pending",
        "a disk check for B cannot certify unsaved A"
    );
}

/// Round-5 P1b: `textDocument/didSave` claims the document is on disk and
/// safe to re-check, so a save-triggered analysis runs on the disk bytes.
/// When the caller's text override differs from disk, that claim is false:
/// the notification is suppressed, and the disk check that a save would
/// start cannot certify the override's early empty publication. The honest
/// answer for the override stays pending.
#[test]
fn a_text_override_change_does_not_send_did_save() {
    // The fixture is content-aware: a trim under the parallel suite can
    // evict this test's idle cached server between the calls, and then the
    // change lands on a fresh server as a first open instead of a
    // didChange. The replay branch keeps that run honest (pending), and the
    // test retries until a run actually exercises the change path.
    let fixture = r#"
init = receive()
# Checks on save, like rust-analyzer 1.99.1: no saved text requested.
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities=dict(
    textDocumentSync=dict(save=dict())))))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
version = did['params']['textDocument']['version']
text = did['params']['textDocument'].get('text', '')
if '{ 2 }' in text:
    # Replay: a fresh server opened directly onto the override text. The
    # early empty publication is certified by no check; the call stays
    # pending and the test retries the scenario.
    publish(uri, [])
    sys.stdin.buffer.read()
else:
    # The disk text opens; its completed check is the result, so the second
    # call reaches the change path.
    progress('rust-analyzer/flycheck/1', 'begin')
    progress('rust-analyzer/flycheck/1', 'end')
    publish(uri, [], version)
    change = receive()  # didChange for the caller's override text
    note(change['method'])
    # A client that sends didSave here starts the disk check below; a client
    # that suppresses it (the override is not on disk) leaves us blocked.
    save = receive()
    note(save['method'])
    progress('rust-analyzer/flycheck/2', 'begin')
    progress('rust-analyzer/flycheck/2', 'end')
    publish(uri, [], change['params']['textDocument']['version'])
    sys.stdin.buffer.read()
"#;
    let settings = LspSettings::open_in_memory().unwrap();
    let mut attempt = 0;
    loop {
        attempt += 1;
        assert!(
            attempt <= 8,
            "the cached server kept getting evicted between the calls"
        );
        let repo = DisposableRepo::new("m38-lsp-p1b-save");
        let root = repo.path("p1bs");
        let document = "src/lib.rs";
        repo.write("p1bs/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
        let server = fake_server(&root, fixture);
        use_fake(&settings, "rust", &server);

        let first = diagnose(&settings, &root, document, None, TEST_BUDGET).unwrap();
        assert_eq!(
            first.status,
            "ok",
            "the open must reach its result: {}",
            harness::lsp::render_report(&first)
        );

        // Now change the text through a caller-supplied override that
        // differs from the disk: the edit path must not claim a save.
        let second = diagnose(
            &settings,
            &root,
            document,
            Some("pub fn a() -> i32 { 2 }\n"),
            Duration::from_secs(4),
        )
        .unwrap();
        assert_eq!(
            second.status,
            "pending",
            "a disk check started by didSave must not certify an override: {}",
            harness::lsp::render_report(&second)
        );
        let log = fs::read_to_string(root.join("log")).unwrap_or_default();
        if !log.contains("didChange") {
            // Evicted between the calls: the change became a first open on a
            // fresh server. Run the scenario again from a clean fixture.
            continue;
        }
        assert!(
            !log.contains("didSave"),
            "a text override that differs from disk must not send didSave: {log}"
        );
        break;
    }
}

/// Round-5 P1c: a first open asks for a fresh analysis. A publication that
/// predates the open analysed the disk content from before the file may
/// have changed and must not satisfy the wait -- even an empty set from a
/// completed workspace check. The result is the server's post-open
/// analysis, not the stale workspace row.
#[test]
fn a_first_open_waits_for_the_post_open_analysis() {
    let repo = DisposableRepo::new("m38-lsp-p1c-fresh");
    let root = repo.path("p1cf");
    repo.write("p1cf/src/a.rs", "pub fn a() -> i32 { 1 }\n");
    repo.write("p1cf/src/b.rs", "pub fn b() -> i32 { 1 }\n");
    // The document URIs exactly as the client will send them.
    let uri_a = format!("file://{}", root.join("src/a.rs").display());
    let uri_b = format!("file://{}", root.join("src/b.rs").display());
    let server = root.join("fresh-lsp");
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

def progress(token, kind):
    send(dict(jsonrpc='2.0', method='$/progress',
              params=dict(token=token, value=dict(kind=kind))))

# The workspace check for the disk content completes before anything is
# opened and publishes empty results for both files: stale by the time any
# file is diagnosed (either file may change on disk since). Staged before
# the handshake response so the client has recorded them before any didOpen:
# deterministic, not a race.
progress('rust-analyzer/flycheck/1', 'begin')
progress('rust-analyzer/flycheck/1', 'end')
send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics',
          params=dict(uri={uri_a}, diagnostics=[])))
send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics',
          params=dict(uri={uri_b}, diagnostics=[])))
init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={{}})))
receive()
# Answer whichever open arrives first. a.rs gets no publication at all: the
# honest answer is pending, never the stale clean result of the workspace
# check. A b.rs open -- on this server or on a replacement after a trim --
# is answered with the server's fresh post-open analysis: a completed check
# and its clean publication are the result.
while True:
    message = receive()
    if message.get('method') != 'textDocument/didOpen':
        continue
    uri = message['params']['textDocument']['uri']
    version = message['params']['textDocument']['version']
    if uri.endswith('a.rs'):
        continue
    progress('rust-analyzer/flycheck/2', 'begin')
    progress('rust-analyzer/flycheck/2', 'end')
    send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics',
              params=dict(uri=uri, version=version, diagnostics=[])))
    break
sys.stdin.buffer.read()
"#,
        uri_a = json!(uri_a),
        uri_b = json!(uri_b),
    );
    fs::write(&server, script).unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);

    // a.rs: the stale workspace publication predates the open and must not
    // certify it; no post-open analysis arrives, so the call stays pending.
    let stale = diagnose(&settings, &root, "src/a.rs", None, Duration::from_secs(1)).unwrap();
    assert_eq!(
        stale.status,
        "pending",
        "a pre-open publication must not certify a first open: {}",
        harness::lsp::render_report(&stale)
    );

    // b.rs: the same stale publication predates its open, but the server's
    // post-open analysis arrives and is the result.
    let fresh = diagnose(&settings, &root, "src/b.rs", None, OK_BUDGET).unwrap();
    assert_eq!(
        fresh.status,
        "ok",
        "the post-open analysis must answer a first open: {}",
        harness::lsp::render_report(&fresh)
    );
    assert!(fresh.diagnostics.is_empty());
}

/// Round-5 P2: the LSP specification puts the saved text of a didSave
/// notification at `params.text`, a sibling of `textDocument` -- not inside
/// `textDocument`. A server that asked for the text must find it where the
/// protocol says it is.
#[test]
fn did_save_with_text_carries_the_text_beside_text_document() {
    // Content-aware like the P1b fixture: a trim between the calls turns the
    // change into a first open on a fresh server; the replay branch keeps
    // that run honest (pending) and the test retries.
    let fixture = r#"
init = receive()
# Asks for the saved text: includeText.
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities=dict(
    textDocumentSync=dict(save=dict(includeText=True))))))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
version = did['params']['textDocument']['version']
text = did['params']['textDocument'].get('text', '')
if '{ 2 }' in text:
    # Replay: a fresh server opened directly onto the edited text. The early
    # empty publication is not a result; the call stays pending.
    publish(uri, [])
    sys.stdin.buffer.read()
else:
    # The disk text opens; its completed check is the result, so the second
    # call reaches the save path.
    progress('rust-analyzer/flycheck/1', 'begin')
    progress('rust-analyzer/flycheck/1', 'end')
    publish(uri, [], version)
    change = receive()  # didChange: the caller's edit, which matches the disk
    note(change['method'])
    save = receive()  # didSave: the text must sit beside textDocument
    with open('save-params.json', 'w') as handle:
        json.dump(save['params'], handle)
    note(save['method'])
    progress('rust-analyzer/flycheck/2', 'begin')
    progress('rust-analyzer/flycheck/2', 'end')
    publish(uri, [], change['params']['textDocument']['version'])
    sys.stdin.buffer.read()
"#;
    let settings = LspSettings::open_in_memory().unwrap();
    let mut attempt = 0;
    loop {
        attempt += 1;
        assert!(
            attempt <= 8,
            "the cached server kept getting evicted between the calls"
        );
        let repo = DisposableRepo::new("m38-lsp-p2-savetext");
        let root = repo.path("p2st");
        let document = "src/lib.rs";
        repo.write("p2st/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
        let server = fake_server(&root, fixture);
        use_fake(&settings, "rust", &server);

        let first = diagnose(&settings, &root, document, None, TEST_BUDGET).unwrap();
        assert_eq!(
            first.status,
            "ok",
            "the open must reach its result: {}",
            harness::lsp::render_report(&first)
        );

        // The caller's edit matches the disk: write the disk to the edited
        // text first, then pass the same text -- the edit path reads the
        // disk to tell an override apart from a save, and matching text
        // keeps didSave valid.
        repo.write("p2st/src/lib.rs", "pub fn a() -> i32 { 2 }\n");
        let second = diagnose(
            &settings,
            &root,
            document,
            Some("pub fn a() -> i32 { 2 }\n"),
            Duration::from_secs(4),
        )
        .unwrap();
        if second.status != "ok" {
            // Evicted between the calls: the edit became a first open on a
            // fresh server. Run the scenario again from a clean fixture.
            continue;
        }
        let params: Value =
            serde_json::from_slice(&fs::read(root.join("save-params.json")).unwrap()).unwrap();
        assert_eq!(
            params.get("text"),
            Some(&json!("pub fn a() -> i32 { 2 }\n")),
            "the saved text must be a sibling of textDocument: {params:?}"
        );
        assert!(
            params["textDocument"].get("text").is_none(),
            "the text must not sit inside textDocument: {params:?}"
        );
        break;
    }
}

/// Round-5 P1c, superseding round-4's keep-on-open: a first open asks for a
/// fresh analysis. A workspace publication that predates the open analysed
/// content that may have changed on disk since, so it is dropped with the
/// open; the result is the server's post-open analysis of the file. (An
/// error the server publishes for a file it has not opened is not a result
/// the caller can keep: the file may be fixed on disk by now, and reporting
/// it would be the same stale-clean defect in the other direction.)
#[test]
fn a_first_open_is_answered_by_the_post_open_analysis() {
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

# The workspace check publishes an error for the not-yet-opened file (no
# version: it predates any open). Staged before the handshake response so
# the client has recorded it before any didOpen: deterministic, not a race.
send(dict(jsonrpc='2.0', method='$/progress',
          params=dict(token='rust-analyzer/flycheck/1', value=dict(kind='begin'))))
send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics', params=dict(
    uri={uri}, diagnostics=[
        dict(range=dict(start=dict(line=0, character=0), end=dict(line=0, character=1)),
             severity=1, message='workspace-error', source='fixture')])))
progress_end = dict(jsonrpc='2.0', method='$/progress',
                    params=dict(token='rust-analyzer/flycheck/1', value=dict(kind='end')))
send(progress_end)
init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={{}})))
receive()
did = receive()  # didOpen of the unchanged file
assert did['method'] == 'textDocument/didOpen'
uri = did['params']['textDocument']['uri']
version = did['params']['textDocument']['version']
# The server's fresh analysis of the opened file, after the open: a
# completed check and its clean publication are the result.
send(dict(jsonrpc='2.0', method='$/progress',
          params=dict(token='rust-analyzer/flycheck/2', value=dict(kind='begin'))))
send(dict(jsonrpc='2.0', method='$/progress',
          params=dict(token='rust-analyzer/flycheck/2', value=dict(kind='end'))))
send(dict(jsonrpc='2.0', method='textDocument/publishDiagnostics', params=dict(
    uri=uri, version=version, diagnostics=[])))
sys.stdin.buffer.read()
"#,
        uri = json!(uri),
    );
    fs::write(&server, script).unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);

    let report = diagnose(&settings, &root, document, None, OK_BUDGET).unwrap();
    assert_eq!(
        report.status,
        "ok",
        "the post-open analysis must answer a first open: {}",
        harness::lsp::render_report(&report)
    );
    assert!(
        report.diagnostics.is_empty(),
        "the pre-open workspace error must not survive the open: {:?}",
        report.diagnostics
    );
}

#[test]
fn cache_pressure_does_not_replace_an_active_server() {
    let repo = DisposableRepo::new("m38-active-cache");
    let root = repo.path("active");
    repo.write("active/main.py", "x = 1");
    repo.write("active/hold", "");
    let settings = LspSettings::open_in_memory().unwrap();
    let server = fake_server(
        &root,
        r#"
init = receive()
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
uri = receive()['params']['textDocument']['uri']
note('opened')
while os.path.exists('hold') and not os.path.exists('release'):
    time.sleep(0.01)
publish(uri, [])
sys.stdin.buffer.read()
"#,
    );
    use_fake(&settings, "python", &server);
    std::thread::scope(|scope| {
        let active = scope.spawn(|| {
            diagnose(&settings, &root, "main.py", None, Duration::from_secs(60)).unwrap()
        });
        let deadline = Instant::now() + Duration::from_secs(60);
        while !root.join("log").exists() {
            assert!(Instant::now() < deadline, "active server never opened");
            std::thread::sleep(Duration::from_millis(10));
        }
        for i in 0..4 {
            repo.write(&format!("other{i}/main.py"), "y = 1");
            let other = repo.path(&format!("other{i}"));
            let exe = other.join("fake-lsp");
            fs::copy(&server, &exe).unwrap();
            let other_settings = LspSettings::open_in_memory().unwrap();
            use_fake(&other_settings, "python", &exe);
            assert_eq!(
                diagnose(&other_settings, &other, "main.py", None, TEST_BUDGET)
                    .unwrap()
                    .status,
                "ok"
            );
        }
        let concurrent =
            scope.spawn(|| diagnose(&settings, &root, "main.py", None, TEST_BUDGET).unwrap());
        fs::write(root.join("release"), "").unwrap();
        assert_eq!(active.join().unwrap().status, "ok");
        assert_eq!(concurrent.join().unwrap().status, "ok");
    });
    assert_eq!(
        fs::read_to_string(root.join("log")).unwrap(),
        "opened\n",
        "cache pressure launched a second server"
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
if n > 0:
    # Keep the replacement handshake open until the test starts the second caller.
    while not os.path.exists('release'):
        time.sleep(0.01)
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
        while fs::read_to_string(root.join("launches"))
            .unwrap_or_default()
            .lines()
            .count()
            < 2
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let second_handle = scope
            .spawn(|| diagnose(&settings, &root, document, None, Duration::from_secs(5)).unwrap());
        fs::write(root.join("release"), "").unwrap();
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

/// A cached server must outlive the thread of the caller that spawned it:
/// `--die-with-parent` ties the confined server's life to its forking thread
/// (PR_SET_PDEATHSIG is thread-scoped), so a server forked by a caller thread
/// is SIGKILLed the moment that caller finishes -- even while another caller
/// still shares the cached server.
///
/// The staging keeps the server in the cache under observation the whole time:
/// the spawning caller opens the document and waits (its publication is gated
/// on a file only the test releases), a holder caller attaches to the same
/// slot and blocks on the server's process lock, so the slot is never idle
/// and no parallel test's cache pressure can evict it. After the spawning
/// caller's thread has finished, the test waits for the thread-scoped kill to
/// land (bounded: with the bug it lands within microseconds, with the fix the
/// server survives), releases the publication, and lets a final caller reuse
/// the cached server. The server must have been reused, not replaced.
#[test]
fn a_cached_server_outlives_the_thread_of_the_caller_that_spawned_it() {
    let repo = DisposableRepo::new("m38-lsp-lifetime");
    let root = repo.path("life");
    let document = "src/lib.rs";
    repo.write("life/src/lib.rs", "pub fn a() -> i32 { 1 }\n");
    let server = fake_server(
        &root,
        r#"
init = receive()
# Every launch marks itself; the first launch also reports its own pid so
# the test can watch for the server's death deterministically.
with open('launches', 'a') as handle:
    handle.write('launch\n')
if not os.path.exists('pid'):
    with open('pid', 'w') as handle:
        handle.write(str(os.getpid()))
send(dict(jsonrpc='2.0', id=init['id'], result=dict(capabilities={})))
receive()
did = receive()
uri = did['params']['textDocument']['uri']
note('opened')
# The publication is gated on a file only the test releases: both earlier
# callers must wait honestly (and report pending) for its whole budget.
while not os.path.exists('go'):
    time.sleep(0.01)
progress('rust-analyzer/flycheck/1', 'begin')
progress('rust-analyzer/flycheck/1', 'end')
# Version 2 satisfies the version the holder's open recorded, so the final
# caller sees this publication as the result of its own open.
publish(uri, [], 2)
sys.stdin.buffer.read()
"#,
    );
    let settings = LspSettings::open_in_memory().unwrap();
    use_fake(&settings, "rust", &server);

    std::thread::scope(|scope| {
        // The spawning caller opens the document and then waits out its budget:
        // the gated server never publishes, so the call ends pending and its
        // thread exits while the server stays cached.
        let spawner = scope
            .spawn(|| diagnose(&settings, &root, document, None, Duration::from_secs(2)).unwrap());

        // Wait until the server holds the document: the spawner is now inside its
        // call, owning the server's process lock for the whole wait.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !root.join("log").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            root.join("log").exists(),
            "the server never received the open"
        );

        // The holder attaches to the same slot and blocks on the process lock the
        // spawner holds: it owns a reference to the slot for the whole observation
        // window, so no parallel test's cache pressure can evict the server from
        // under this test. Its budget far covers the waits below.
        let holder = scope
            .spawn(|| diagnose(&settings, &root, document, None, Duration::from_secs(30)).unwrap());

        // The spawner waits out its budget, finishes pending, and its thread
        // exits: with the thread-scoped kill the server dies here. The bounded
        // /proc wait settles which happened while the holder keeps the slot pinned.
        let spawner_report = spawner.join().unwrap();
        assert_eq!(
            spawner_report.status,
            "pending",
            "the gated server must not answer the spawning caller: {}",
            harness::lsp::render_report(&spawner_report)
        );
        let pid: u32 = fs::read_to_string(root.join("pid"))
            .unwrap()
            .trim()
            .parse()
            .expect("the server must report its pid");
        let server_proc = Path::new("/proc").join(pid.to_string());
        let deadline = Instant::now() + Duration::from_millis(500);
        while server_proc.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        // Release the gated publication, then let the final caller reuse the
        // cached server: with the fix it finds the server alive and reuses it.
        // With the bug the server is already gone: the holder either finds the
        // dead slot, evicts it and cold-starts a replacement (the launches count
        // below catches that), or waits on the dying server and fails its own
        // status check above.
        fs::write(root.join("go"), "").unwrap();
        let final_handle = scope
            .spawn(|| diagnose(&settings, &root, document, None, Duration::from_secs(10)).unwrap());
        let final_report = final_handle.join().unwrap();
        assert_eq!(
            final_report.status,
            "ok",
            "the final caller must get a result from the cached server: {}",
            harness::lsp::render_report(&final_report)
        );
        assert!(final_report.diagnostics.is_empty());

        let holder_report = holder.join().unwrap();
        assert_eq!(
            holder_report.status,
            "ok",
            "the holder must also get the result from the one cached server: {}",
            harness::lsp::render_report(&holder_report)
        );
    });

    let launches = fs::read_to_string(root.join("launches")).unwrap_or_default();
    assert_eq!(
        launches.lines().count(),
        1,
        "the cached server must be reused after its spawning caller's thread \
         exited, not replaced; got {} launches: {launches}",
        launches.lines().count()
    );
}
