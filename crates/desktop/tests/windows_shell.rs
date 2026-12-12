#![cfg(all(windows, feature = "native"))]

//! Windows-native automation smoke test. It launches the real binary against
//! a tiny_http fixture controller and verifies, from the loaded page: launch,
//! origin policy (off-origin top-level and frame navigations are cancelled,
//! unsupported schemes too), IPC isolation (no Tauri scripts) and the bridge
//! surface (frozen API, numeric code table, top-level-only posts; a
//! child-frame post is dropped by the frame routing). No live data: every
//! response is a fixture, and the app config and data roots are redirected to
//! a temporary folder. Shell diagnostics arrive on stderr with
//! ENTROPY_DESKTOP_SMOKE=1.

use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tiny_http::{Header, Response, Server};

/// The probe page. It reports every check as `name:0|1` through `/report`,
/// forges bridge messages before and after the title bar registration, loads
/// a same-origin child frame that posts, and finally attempts an off-origin
/// top-level navigation that must be cancelled.
const PROBE_JS: &str = r#"
const out = [];
const report = (name, ok) => out.push(name + ':' + (ok ? '1' : '0'));
report('no-ipc', typeof window.__TAURI__ === 'undefined' && typeof window.__TAURI_INTERNALS__ === 'undefined' && typeof window.ipc === 'undefined' && typeof window.webkit === 'undefined');
report('no-cookie', !document.cookie.includes('entropy_session'));
const bridge = window.entropyDesktop;
report('bridge', !!bridge && bridge.desktop === true && bridge.platform === 'windows' && Object.isFrozen(bridge) && typeof bridge.close === 'function' && typeof bridge.setTitleBar === 'function');
report('bridge-hidden', !!bridge && typeof bridge.open === 'undefined' && typeof bridge.version === 'string');
try { window.entropyDesktop = { desktop: false }; } catch (e) {}
report('bridge-frozen', window.entropyDesktop === bridge);
setTimeout(() => {
  // Forged posts before the title bar registers: the payload rules must
  // drop every string, object, boolean and NaN by type, and every
  // out-of-range or fractional number by the code table. The valid code 4
  // passes validation and is dropped by the state machine.
  for (const m of [
    { cmd: 'close' },
    true,
    NaN,
    '{"cmd":"close"}',
    999,
    -4,
    4.5,
    'x'.repeat(1 << 20),
    4,
  ]) { try { window.chrome.webview.postMessage(m); } catch (e) {} }
  bridge.setTitleBar(true);
  const frame = document.createElement('iframe');
  frame.src = location.origin + '/child.html';
  const cross = document.createElement('iframe');
  cross.src = '__OUTSIDE__/child.html';
  // Chromium can reject a renderer-initiated top-level data: navigation
  // before WebView2 sees it. Exercise the same policy in a frame as well.
  const unsupported = document.createElement('iframe');
  unsupported.src = 'data:text/html,bad';
  window.addEventListener('message', (m) => {
    if (m.source !== frame.contentWindow || typeof m.data !== 'string' || !m.data.startsWith('child-ran:')) return;
    report('child-posted', m.data === 'child-ran:object');
    // The data: navigation must be refused for the unsupported scheme, then
    // the off-origin top-level navigation must be refused outright.
    fetch('/report?items=' + encodeURIComponent(out.join(',')))
      .then(() => {
        location.href = 'data:text/html,bad';
        setTimeout(() => { location.href = '__OUTSIDE__/top'; }, 300);
      })
      .catch(() => { location.href = '__OUTSIDE__/top'; });
  });
  document.documentElement.append(frame, cross, unsupported);
}, 100);
"#;

/// The same-origin child frame. Per Microsoft docs its `postMessage` goes to
/// `CoreWebView2Frame.WebMessageReceived`, which the shell never registers,
/// so these posts are dropped: the test must not require that the child's
/// Close is accepted. The child only confirms that its script ran and that
/// `chrome.webview` is visible there.
const CHILD_JS: &str = r#"
for (const m of ['{"cmd":"close"}', 3, 4, 'x'.repeat(1 << 20)]) { try { window.chrome.webview.postMessage(m); } catch (e) {} }
parent.postMessage('child-ran:' + typeof (window.chrome && window.chrome.webview), '*');
"#;

const PROBE_HTML: &str = "<!doctype html><title>waiting</title><script src='/probe.js'></script>";
const CHILD_HTML: &str = "<!doctype html><script src='/child.js'></script>";

fn respond(req: tiny_http::Request, body: &str, media: &str) {
    let _ = req.respond(
        Response::from_string(body).with_header(Header::from_bytes("Content-Type", media).unwrap()),
    );
}

#[test]
fn windows_shell_enforces_origin_and_bridge() {
    let panel = Server::http("127.0.0.1:0").unwrap();
    let panel_origin = format!("http://{}", panel.server_addr());
    let outside = Server::http("127.0.0.1:0").unwrap();
    let outside_origin = format!("http://{}", outside.server_addr());

    let items: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let reported = Arc::new(AtomicBool::new(false));

    // Fixture controller: serves the probe and collects its report.
    {
        let (items, reported) = (items.clone(), reported.clone());
        let js = PROBE_JS.replace("__OUTSIDE__", &outside_origin);
        thread::spawn(move || loop {
            let Ok(Some(req)) = panel.recv_timeout(Duration::from_secs(120)) else {
                break;
            };
            let url = req.url().to_string();
            if let Some((path, query)) = url.split_once('?') {
                if path == "/report" {
                    if let Some(values) = query
                        .strip_prefix("items=")
                        .and_then(|v| urlencoding_decode(v))
                    {
                        items
                            .lock()
                            .expect("items lock")
                            .extend(values.split(',').map(str::to_string));
                        reported.store(true, Ordering::SeqCst);
                    }
                    let _ = req.respond(Response::from_string("").with_status_code(204));
                    continue;
                }
            }
            match url.as_str() {
                "/" => respond(req, PROBE_HTML, "text/html"),
                "/probe.js" => respond(req, &js, "application/javascript"),
                "/child.html" => respond(req, CHILD_HTML, "text/html"),
                "/child.js" => respond(req, CHILD_JS, "application/javascript"),
                _ => {
                    let _ = req.respond(Response::from_string("not found").with_status_code(404));
                }
            }
        });
    }
    // Foreign origin: any request here means a cancellation did not happen.
    {
        let hits = hits.clone();
        thread::spawn(move || loop {
            let Ok(Some(req)) = outside.recv_timeout(Duration::from_secs(120)) else {
                break;
            };
            hits.lock().expect("hits lock").push(req.url().to_string());
            respond(req, "<!doctype html><title>outside</title>", "text/html");
        });
    }

    let temp = std::env::temp_dir().join(format!("entropy-w7-smoke-{}", std::process::id()));
    std::fs::create_dir_all(&temp).expect("create temp app data");
    let mut child = Command::new(env!("CARGO_BIN_EXE_entropy-desktop"))
        .arg("--controller")
        .arg(&panel_origin)
        .env("APPDATA", &temp)
        .env("LOCALAPPDATA", &temp)
        .env("ENTROPY_DESKTOP_SMOKE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn entropy-desktop");

    // Collect the shell diagnostics until the process ends.
    let stderr_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let stderr_log = stderr_log.clone();
        let stderr = child.stderr.take().expect("piped stderr");
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                stderr_log.lock().expect("stderr lock").push(line);
            }
        });
    }

    // Wait for the probe report, then a grace period for the final
    // off-origin navigation attempt to be cancelled.
    let deadline = Instant::now() + Duration::from_secs(90);
    while !reported.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(200));
    }
    assert!(
        reported.load(Ordering::SeqCst),
        "the probe never reported; shell log: {:?}",
        stderr_log.lock().expect("stderr lock")
    );
    thread::sleep(Duration::from_secs(2));
    let _ = child.kill();
    let _ = child.wait();

    let items = items.lock().expect("items lock").clone();
    let hits = hits.lock().expect("hits lock").clone();
    let log = stderr_log.lock().expect("stderr lock").join("\n");

    // Every probe check must pass, including the same-origin child's
    // confirmation that the bridge surface is visible there. The child's
    // posts are dropped by the frame routing, so visibility is all the test
    // requires of the child.
    for expected in [
        "no-ipc:1",
        "no-cookie:1",
        "bridge:1",
        "bridge-hidden:1",
        "bridge-frozen:1",
        "child-posted:1",
    ] {
        assert!(
            items.iter().any(|item| item == expected),
            "probe check {expected} missing or failed; report: {items:?}, shell log:\n{log}"
        );
    }
    // No off-origin request may reach the foreign server: the cross-origin
    // iframe and the final top-level navigation are cancelled.
    assert!(
        hits.is_empty(),
        "off-origin requests reached the foreign server: {hits:?}"
    );
    // The shell enforced the rules: forged payloads were dropped by type,
    // the fractional and out-of-range numbers by the code table, the valid
    // code passed validation and was dropped by the state machine, and both
    // the unsupported-scheme and the off-origin navigations were cancelled
    // before the documents loaded. The child's posts are dropped by the
    // frame routing, so no child command may appear here.
    for expected in [
        "entropy-smoke: bridge rejected payload",
        "entropy-smoke: bridge rejected code",
        "entropy-smoke: bridge accepted 4",
        "entropy-smoke: frame navigation cancelled http:",
        "entropy-smoke: frame navigation cancelled data:",
        "entropy-smoke: navigation cancelled http:",
    ] {
        assert!(
            log.contains(expected),
            "shell diagnostic {expected:?} missing; shell log:\n{log}"
        );
    }
    assert!(
        !log.contains("entropy-smoke: bridge command"),
        "a bridge command dispatched although only the top-level document may post: shell log:\n{log}"
    );
    std::fs::remove_dir_all(temp).ok();
}

/// Minimal percent-decoding for the report query (the probe encodes with
/// encodeURIComponent; only commas, colons and alphanumerics occur).
fn urlencoding_decode(value: &str) -> Option<String> {
    let mut out = String::new();
    let mut bytes = value.bytes();
    loop {
        match bytes.next() {
            None => break Some(out),
            Some(b'%') => {
                let hi = bytes.next()?;
                let lo = bytes.next()?;
                let pair = [hi, lo];
                let hex = std::str::from_utf8(&pair).ok()?;
                out.push(char::from_u32(u32::from_str_radix(hex, 16).ok()?)?);
            }
            Some(b'+') => out.push(' '),
            Some(b) => out.push(b as char),
        }
    }
}
