//! One controller-owned Chromium session, isolated by scope and driven over
//! a private CDP pipe. No debug port, global browser profile, or shell input.

use crate::browser_proxy::{Destinations, Proxy};
use crate::chat_attachments::{AttachmentKind, AttachmentStore};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(5 * 60);
const TIMEOUT: Duration = Duration::from_secs(20);
const MISSING: &str = "no Chromium found; set ENTROPY_CHROMIUM";
const MAX_FRAME: u64 = 16 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Scope {
    Card(String, String),
    Chat(String, Option<String>),
}

struct Request {
    scope: Scope,
    attachment_scope: Option<(Arc<AttachmentStore>, String)>,
    args: Value,
    destinations: Destinations,
    deadline: Instant,
    reply: mpsc::Sender<Result<String, String>>,
    cancellation: Option<crate::subagents::Cancellation>,
    preview_limit: usize,
}

struct Worker {
    send: mpsc::SyncSender<Request>,
    join: JoinHandle<()>,
}

pub struct Browser {
    root: PathBuf,
    executable: Option<PathBuf>,
    worker: Mutex<Option<Worker>>,
    controller_address: Mutex<Option<std::net::SocketAddr>>,
}

fn format_read_page(title: &str, visible: &Value, limit: usize) -> Result<String, String> {
    let offset = visible["offset"]
        .as_u64()
        .ok_or("browser read did not return an offset")?;
    let text = visible["text"]
        .as_str()
        .ok_or("browser read did not return text")?;
    let end = offset
        .checked_add(text.encode_utf16().count() as u64)
        .ok_or("browser read offset overflow")?;
    let more = visible["next_offset"].as_u64().is_some();
    let render = |title: &str, part: &str| {
        let next = (more || part.len() < text.len()).then(|| {
            if part.len() == text.len() {
                end
            } else {
                offset + part.encode_utf16().count() as u64
            }
        });
        json!({"title":title,"text":part,"offset":offset,"next_offset":next}).to_string()
    };
    let size = |output: &str| crate::tool_text::model("browser", output).len();
    let fit =
        |title: &str| crate::tools::fit_text_page(text, limit, |part| render(title, part), size);
    if let Some(page) = fit(title) {
        return Ok(page);
    }
    // Browser read carries a title, but no URL. Keep a short title only if
    // the complete frame fits; source offsets never depend on metadata.
    let end = title.floor_char_boundary(title.len().min(128));
    if end < title.len() {
        let title = format!("{}…", &title[..end]);
        if let Some(page) = fit(&title) {
            return Ok(page);
        }
    }
    if let Some(page) = fit("") {
        return Ok(page);
    }
    let empty = render("", "");
    if size(&empty) <= limit {
        return Ok(empty);
    }
    // Leave the offset unchanged when no text was shown.
    let marker = if more || !text.is_empty() {
        format!("offset={offset}")
    } else {
        "end of page".into()
    };
    Ok(if marker.len() <= limit {
        marker
    } else {
        "[cut]"[..limit.min(5)].to_owned()
    })
}

pub(crate) fn repage_read(output: &str, limit: usize) -> Option<String> {
    let page: Value = serde_json::from_str(output).ok()?;
    if page.as_object()?.len() != 4 {
        return None;
    }
    let title = page["title"].as_str()?;
    page.get("next_offset")?;
    let offset = page["offset"].as_u64()?;
    let count = page["text"].as_str()?.encode_utf16().count() as u64;
    let end = offset.checked_add(count)?;
    if !page["next_offset"].is_null() && page["next_offset"].as_u64()? != end {
        return None;
    }
    let output = format_read_page(title, &page, limit).ok()?;
    Some(crate::tool_text::model("browser", &output).into_owned())
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        return path
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
    }
    #[cfg(not(unix))]
    {
        // Windows can only launch program files directly, so the Chromium
        // path must be a real executable (W6 of the Windows port).
        path.metadata().is_ok_and(|meta| {
            meta.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("exe"))
        })
    }
}

pub fn find_chromium() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ENTROPY_CHROMIUM") {
        let path = PathBuf::from(path);
        return executable(&path).then_some(path);
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            #[cfg(unix)]
            let names = ["chromium", "chromium-browser", "google-chrome"];
            #[cfg(not(unix))]
            let names = ["chromium.exe", "chrome.exe"];
            for name in names {
                let path = dir.join(name);
                if executable(&path) {
                    return Some(path);
                }
            }
        }
    }
    let cache = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            #[cfg(unix)]
            let home = std::env::var_os("HOME")?;
            #[cfg(not(unix))]
            let home = std::env::var_os("LOCALAPPDATA")?;
            #[cfg(unix)]
            let cache = PathBuf::from(home).join(".cache/ms-playwright");
            #[cfg(not(unix))]
            let cache = PathBuf::from(home).join("ms-playwright");
            Some(cache)
        })?;
    let dirs = std::fs::read_dir(cache).ok()?.flatten();
    dirs.filter_map(|entry| {
        let name = entry.file_name();
        let (kind, version) = name.to_str()?.rsplit_once('-')?;
        #[cfg(unix)]
        let path = match kind {
            "chromium" => entry.path().join("chrome-linux64/chrome"),
            "chromium_headless_shell" => entry
                .path()
                .join("chrome-headless-shell-linux64/chrome-headless-shell"),
            _ => return None,
        };
        #[cfg(not(unix))]
        let path = match kind {
            // Playwright ships Windows Chromium as chrome-win; the older
            // chrome-win32 layout is still accepted.
            "chromium" if entry.path().join("chrome-win/chrome.exe").is_file() => {
                entry.path().join("chrome-win/chrome.exe")
            }
            "chromium" if entry.path().join("chrome-win32/chrome.exe").is_file() => {
                entry.path().join("chrome-win32/chrome.exe")
            }
            _ => return None,
        };
        Some((version.parse::<u32>().ok()?, kind == "chromium", path))
    })
    .filter(|(_, _, path)| executable(path))
    .max()
    .map(|(_, _, path)| path)
}

impl Browser {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.into(),
            executable: None,
            worker: Mutex::new(None),
            controller_address: Mutex::new(
                std::env::var("ENTROPY_LISTEN")
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .or_else(|| "127.0.0.1:8080".parse().ok()),
            ),
        }
    }

    pub fn with_executable(root: &Path, executable: PathBuf) -> Self {
        let mut browser = Self::new(root);
        browser.executable = Some(executable);
        browser
    }

    pub(crate) fn set_controller_address(&self, address: std::net::SocketAddr) {
        if let Ok(mut current) = self.controller_address.lock() {
            *current = Some(address);
        }
    }

    pub(crate) fn destinations(&self, allowlist: &[String]) -> Result<Destinations, String> {
        Ok(Destinations {
            controller: *self
                .controller_address
                .lock()
                .map_err(|err| err.to_string())?,
            allowlist: allowlist.to_vec(),
        })
    }

    /// The controller's own listen address, so fetches can refuse to call
    /// themselves. None until the server binds.
    pub(crate) fn controller_address(&self) -> Option<std::net::SocketAddr> {
        *self.controller_address.lock().ok()?
    }

    pub fn call(
        &self,
        project: &str,
        card: Option<&str>,
        session: Option<&str>,
        attachment_scope: Option<(Arc<AttachmentStore>, String)>,
        args: &Value,
        allowlist: &[String],
    ) -> Result<String, String> {
        self.call_in_run(
            project,
            card,
            session,
            attachment_scope,
            args,
            allowlist,
            None,
            48 * 1024,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn call_in_run(
        &self,
        project: &str,
        card: Option<&str>,
        session: Option<&str>,
        attachment_scope: Option<(Arc<AttachmentStore>, String)>,
        args: &Value,
        allowlist: &[String],
        cancellation: Option<&crate::subagents::Cancellation>,
        preview_limit: usize,
    ) -> Result<String, String> {
        let destinations = self.destinations(allowlist)?;
        let action = args["action"]
            .as_str()
            .ok_or("browser action is required")?;
        match action {
            "open" => {
                let url = args["url"]
                    .as_str()
                    .filter(|url| url.len() <= 4096)
                    .ok_or("browser URL is required (up to 4096 bytes)")?;
                destinations.check_url(url)?;
            }
            "click" | "type" => {
                args["selector"]
                    .as_str()
                    .filter(|selector| !selector.is_empty() && selector.len() <= 1024)
                    .ok_or("a CSS selector is required (up to 1024 bytes)")?;
                if action == "type" {
                    args["text"]
                        .as_str()
                        .filter(|text| text.len() <= 4096)
                        .ok_or("browser text is required (up to 4096 bytes)")?;
                }
            }
            "read" => {
                if args
                    .get("limit")
                    .is_some_and(|limit| !limit.as_u64().is_some_and(|n| (1..=6000).contains(&n)))
                {
                    return Err("browser read limit must be an integer from 1 to 6000".into());
                }
            }
            "screenshot" | "close" => {}
            _ => return Err("unsupported browser action".into()),
        }
        let deadline = Instant::now() + TIMEOUT;
        let scope = match card {
            Some(id) => Scope::Card(project.into(), id.into()),
            None => Scope::Chat(project.into(), session.map(str::to_string)),
        };
        let send = {
            let mut slot = self.worker.lock().map_err(|err| err.to_string())?;
            if slot.is_none() {
                if action != "open" {
                    return Err("no browser session; use browser open first".into());
                }
                let path = match &self.executable {
                    Some(path) => executable(path).then(|| path.clone()),
                    None => find_chromium(),
                }
                .ok_or(MISSING)?;
                let root = self.root.canonicalize().map_err(|err| err.to_string())?;
                let (send, recv) = mpsc::sync_channel(8);
                let join = thread::Builder::new()
                    .name("entropy-browser".into())
                    .spawn(move || serve(recv, root, path))
                    .map_err(|err| err.to_string())?;
                *slot = Some(Worker { send, join });
            }
            slot.as_ref().expect("browser worker exists").send.clone()
        };
        let (reply, receive) = mpsc::channel();
        send.try_send(Request {
            scope,
            attachment_scope,
            args: args.clone(),
            destinations,
            reply,
            deadline,
            cancellation: cancellation.map(|token| token.for_operation()),
            preview_limit,
        })
        .map_err(|_| "browser is busy")?;
        receive
            .recv_timeout(TIMEOUT + Duration::from_secs(1))
            .map_err(|_| "browser action timed out")?
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(worker) = self
            .worker
            .get_mut()
            .unwrap_or_else(|err| err.into_inner())
            .take()
        {
            drop(worker.send);
            let _ = worker.join.join();
        }
    }
}

fn serve(recv: mpsc::Receiver<Request>, root: PathBuf, executable: PathBuf) {
    let mut active: Option<(Scope, Destinations, Page)> = None;
    let mut last_used = Instant::now();
    loop {
        let request = if active.is_some() {
            match recv.recv_timeout(IDLE.saturating_sub(last_used.elapsed())) {
                Ok(request) => request,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    active = None;
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match recv.recv() {
                Ok(request) => request,
                Err(_) => break,
            }
        };
        if let Some(reason) = request
            .cancellation
            .as_ref()
            .and_then(|token| token.reason())
        {
            let _ = request.reply.send(Err(reason.into()));
            continue;
        }
        if request.deadline <= Instant::now() {
            let _ = request.reply.send(Err("browser action timed out".into()));
            continue;
        }
        if last_used.elapsed() >= IDLE {
            active = None;
        }
        let action = request.args["action"].as_str().expect("validated action");
        let result = if active
            .as_ref()
            .is_some_and(|(scope, _, _)| scope != &request.scope)
        {
            Err("browser in use by another session or card".into())
        } else if action == "close" {
            active = None;
            Ok("browser closed".into())
        } else {
            if active
                .as_ref()
                .is_some_and(|(_, policy, _)| policy != &request.destinations)
            {
                active = None;
            }
            let open = if active.is_none() && action == "open" {
                Page::launch(
                    &executable,
                    request.destinations.clone(),
                    request.deadline,
                    request.cancellation.clone(),
                )
                .map(|page| active = Some((request.scope, request.destinations, page)))
            } else {
                Ok(())
            };
            open.and_then(|()| {
                last_used = Instant::now();
                let (_, _, page) = active
                    .as_mut()
                    .ok_or("no browser session; use browser open first")?;
                page.cancellation.clone_from(&request.cancellation);
                let result = page.action(
                    &root,
                    &request.args,
                    request.deadline,
                    request.attachment_scope.as_ref(),
                    request.preview_limit,
                );
                let interrupted = page.cancellation.take().and_then(|token| token.reason());
                if interrupted.is_some() || (result.is_err() && (action == "open" || page.failed)) {
                    active = None;
                }
                if let Some(reason) = interrupted {
                    return Err(reason.into());
                }
                result
            })
        };
        let _ = request.reply.send(result);
    }
}

struct Page {
    child: Child,
    profile: PathBuf,
    send: Option<mpsc::SyncSender<Vec<u8>>>,
    receive: mpsc::Receiver<Value>,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    session: String,
    next_id: u64,
    loaded: Option<String>,
    failed: bool,
    proxy: Proxy,
    cancellation: Option<crate::subagents::Cancellation>,
    /// Windows has no process groups: the Job object holds the whole
    /// Chromium tree so drop can end it together (W6 of the Windows port).
    #[cfg(windows)]
    job: Option<crate::windows_exec::Job>,
}

impl Drop for Page {
    fn drop(&mut self) {
        self.send.take();
        #[cfg(unix)]
        {
            // Chromium and its children share this process group; kill the
            // group, not just the parent that owns the debugging pipe.
            let _ = Command::new("/usr/bin/kill")
                .args(["-KILL", "--", &format!("-{}", self.child.id())])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(windows)]
        if let Some(job) = self.job.as_ref() {
            // Closing the job would also end the tree; terminate explicitly
            // so the child cannot outlive this drop by a scheduling accident.
            job.terminate(1);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        #[cfg(windows)]
        self.job.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

/// Chromium puts Unix sockets below its profile, and a socket path is short.
/// A long temporary directory gives way to `/tmp`.
fn profile_parent(temp: PathBuf) -> PathBuf {
    if cfg!(unix) && temp.as_os_str().len() > 12 && Path::new("/tmp").is_dir() {
        return PathBuf::from("/tmp");
    }
    temp
}

impl Page {
    fn launch(
        binary: &Path,
        destinations: Destinations,
        deadline: Instant,
        cancellation: Option<crate::subagents::Cancellation>,
    ) -> Result<Self, String> {
        let binary = binary.canonicalize().map_err(|_| MISSING)?;
        let proxy = Proxy::start(destinations).map_err(|err| format!("browser proxy: {err}"))?;
        let scratch = profile_parent(std::env::temp_dir());
        if !scratch.is_dir() {
            return Err(format!(
                "Chromium scratch directory {} is unavailable",
                scratch.display()
            ));
        }
        let profile = scratch.join(format!("entropy-cdp-{}", uuid::Uuid::new_v4()));
        crate::owner_only::create_dir(&profile, false).map_err(|err| err.to_string())?;
        let mut args: Vec<String> = [
            "--headless",
            "--remote-debugging-pipe",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-default-apps",
            "--disable-breakpad",
            "--disable-crash-reporter",
            "--disable-dev-shm-usage",
            "--disable-gpu",
            "--disable-quic",
            "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
            "--proxy-bypass-list=<-loopback>",
            "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
            "--window-size=1280,800",
        ]
        .iter()
        .map(|flag| (*flag).to_owned())
        .collect();
        args.push(format!("--proxy-server=http://{}", proxy.address()));
        args.push(format!("--user-data-dir={}", profile.display()));
        args.push("about:blank".to_owned());
        #[cfg(unix)]
        let mut command = {
            // Chromium expects read/write descriptors 3 and 4. Remap the
            // child pipes with a fixed script; the executable and flags are
            // argv, not code.
            let mut command = Command::new("/bin/bash");
            command
                .args([
                    "-c",
                    "exec \"$@\" 3<&0 4>&1 </dev/null >/dev/null",
                    "entropy-chromium",
                ])
                .arg(&binary)
                .args(&args);
            command
        };
        #[cfg(not(unix))]
        let (mut command, pipes, child_handles) = {
            use crate::windows_paths::{anonymous_pipe, PipeEnd};
            // Chromium reads CDP commands from the first pipe handle and
            // writes events to the second (`--remote-debugging-io-pipes`,
            // Chrome and Edge 154+). The parent keeps the other ends for
            // the pump threads; no shell and no debug port are involved.
            let (parent_in, child_in) =
                anonymous_pipe(PipeEnd::Read).map_err(|err| format!("browser pipes: {err}"))?;
            let (parent_out, child_out) =
                anonymous_pipe(PipeEnd::Write).map_err(|err| format!("browser pipes: {err}"))?;
            let switch = format!(
                "--remote-debugging-io-pipes={},{}",
                child_in as usize, child_out as usize
            );
            let position = args
                .iter()
                .position(|arg| arg == "--remote-debugging-pipe")
                .expect("the pipe flag is always present");
            args.insert(position + 1, switch);
            let mut command = Command::new(&binary);
            command.args(&args);
            (command, (parent_in, parent_out), (child_in, child_out))
        };
        #[cfg(not(unix))]
        command
            .current_dir(&profile)
            .env_clear()
            .env("USERPROFILE", &profile)
            .env("LOCALAPPDATA", &profile)
            .env("APPDATA", &profile)
            .env("TEMP", &profile)
            .env("TMP", &profile)
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        for key in ["SystemRoot", "WINDIR", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        #[cfg(unix)]
        command
            .current_dir(&profile)
            .env_clear()
            .env("HOME", &profile)
            .env("TMPDIR", &profile)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Windows has no process groups: a Job object created before the
        // spawn holds the whole Chromium tree, so drop can end it together.
        #[cfg(windows)]
        let job = crate::windows_exec::Job::create()
            .map_err(|err| format!("could not start Chromium: {err}"))?;
        #[cfg(unix)]
        let spawned = {
            use std::os::unix::process::CommandExt;
            command.process_group(0).spawn()
        };
        #[cfg(windows)]
        let spawned = command.spawn();
        let child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let _ = std::fs::remove_dir(&profile);
                return Err(format!("could not start Chromium: {error}"));
            }
        };
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            if let Err(err) = job.assign(AsRawHandle::as_raw_handle(&child)) {
                let _ = std::fs::remove_dir(&profile);
                return Err(format!("could not start Chromium: {err}"));
            }
            // CreateProcess duplicated the inheritable handles; the parent
            // no longer needs its own copies.
            for handle in [child_handles.0, child_handles.1] {
                unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
            }
        }
        #[cfg(unix)]
        let mut child = child;
        #[cfg(windows)]
        let mut input = pipes.0;
        #[cfg(windows)]
        let output = pipes.1;
        #[cfg(unix)]
        let mut input = child.stdin.take().expect("piped input");
        #[cfg(unix)]
        let output = child.stdout.take().expect("piped output");
        let (send, writes) = mpsc::sync_channel::<Vec<u8>>(1);
        let (frames, receive) = mpsc::sync_channel(128);
        let mut page = Self {
            child,
            profile,
            send: Some(send),
            receive,
            reader: None,
            writer: None,
            session: String::new(),
            next_id: 1,
            loaded: None,
            failed: false,
            proxy,
            cancellation,
            #[cfg(windows)]
            job: Some(job),
        };
        page.writer = Some(
            thread::Builder::new()
                .spawn(move || {
                    for frame in writes {
                        if input.write_all(&frame).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|err| err.to_string())?,
        );
        page.reader = Some(
            thread::Builder::new()
                .spawn(move || {
                    let mut reader = BufReader::new(output);
                    let mut buf = Vec::new();
                    loop {
                        buf.clear();
                        if (&mut reader)
                            .take(MAX_FRAME)
                            .read_until(0, &mut buf)
                            .is_err()
                            || buf.pop() != Some(0)
                        {
                            break;
                        }
                        let Ok(frame) = serde_json::from_slice::<Value>(&buf) else {
                            break;
                        };
                        if (frame["id"].is_number() || frame["method"] == "Page.lifecycleEvent")
                            && frames.try_send(frame).is_err()
                        {
                            break;
                        }
                    }
                })
                .map_err(|err| err.to_string())?,
        );
        let target = page
            .cdp(
                "Target.createTarget",
                json!({"url":"about:blank"}),
                false,
                deadline,
            )
            .map_err(|err| format!("Chromium could not start its CDP session: {err}"))?;
        let session = page.cdp(
            "Target.attachToTarget",
            json!({"targetId":target["targetId"],"flatten":true}),
            false,
            deadline,
        )?;
        page.session = session["sessionId"]
            .as_str()
            .ok_or("Chromium returned no page session")?
            .into();
        page.cdp("Page.enable", json!({}), true, deadline)?;
        page.cdp(
            "Page.setLifecycleEventsEnabled",
            json!({"enabled":true}),
            true,
            deadline,
        )?;
        page.cdp("Network.enable", json!({}), true, deadline)?;
        page.cdp(
            "Network.setBlockedURLs",
            json!({"urls":["file:*","filesystem:*","ftp:*","chrome:*","chrome-extension:*"]}),
            true,
            deadline,
        )?;
        Ok(page)
    }

    fn next(&mut self, deadline: Instant) -> Result<Value, String> {
        loop {
            if let Some(reason) = self.cancellation.as_ref().and_then(|token| token.reason()) {
                self.failed = true;
                return Err(reason.into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.failed = true;
                return Err("Chromium CDP timed out".into());
            }
            match self
                .receive
                .recv_timeout(left.min(Duration::from_millis(50)))
            {
                Ok(frame) => return Ok(frame),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.failed = true;
                    return Err("Chromium closed its CDP pipe".into());
                }
            }
        }
    }

    fn remember_load(&mut self, frame: &Value) {
        if frame["sessionId"] == self.session
            && frame["method"] == "Page.lifecycleEvent"
            && frame["params"]["name"] == "load"
        {
            self.loaded = frame["params"]["loaderId"].as_str().map(str::to_string);
        }
    }

    fn cdp(
        &mut self,
        method: &str,
        params: Value,
        page: bool,
        deadline: Instant,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = json!({"id":id,"method":method,"params":params});
        if page {
            request["sessionId"] = json!(self.session);
        }
        let mut frame = request.to_string().into_bytes();
        frame.push(0);
        self.send
            .as_ref()
            .expect("open CDP writer")
            .try_send(frame)
            .map_err(|_| {
                self.failed = true;
                "Chromium CDP pipe is unavailable"
            })?;
        loop {
            let frame = self.next(deadline)?;
            if frame["id"] == id {
                return match frame.get("error") {
                    Some(err) => Err(format!(
                        "Chromium {method} failed: {}",
                        err["message"].as_str().unwrap_or("unknown error")
                    )),
                    None => Ok(frame["result"].clone()),
                };
            }
            self.remember_load(&frame);
        }
    }

    fn evaluate(&mut self, expression: &str, deadline: Instant) -> Result<Value, String> {
        let result = self.cdp(
            "Runtime.evaluate",
            json!({"expression":expression,"returnByValue":true}),
            true,
            deadline,
        )?;
        if result.get("exceptionDetails").is_some() {
            return Err("browser could not access the page or selector".into());
        }
        Ok(result["result"]["value"].clone())
    }

    fn action(
        &mut self,
        root: &Path,
        args: &Value,
        deadline: Instant,
        attachment_scope: Option<&(Arc<AttachmentStore>, String)>,
        preview_limit: usize,
    ) -> Result<String, String> {
        let action = args["action"].as_str().expect("validated action");
        if action == "open" {
            self.loaded = None;
            self.proxy.take_blocked();
            let page = self.cdp("Page.navigate", json!({"url": args["url"]}), true, deadline)?;
            if page.get("errorText").is_some() || page["isDownload"] == true {
                return Err(self
                    .proxy
                    .take_blocked()
                    .unwrap_or_else(|| "Chromium could not open the URL".into()));
            }
            if let Some(loader_id) = page["loaderId"].as_str() {
                while self.loaded.as_deref() != Some(loader_id) {
                    let frame = self.next(deadline)?;
                    self.remember_load(&frame);
                }
            }
        }
        // Do not expose data from pages that navigated to a system URL.
        let title = self.evaluate(
            "['http:', 'https:'].includes(location.protocol) ? document.title.slice(0, 500) : null",
            deadline,
        )?;
        let title = title
            .as_str()
            .ok_or("browser allows only http and https pages")?;
        match action {
            "open" => Ok(json!({"title":title}).to_string()),
            "read" => {
                let offset = args["offset"].as_u64().unwrap_or(0).min(u32::MAX.into());
                let limit = args["limit"].as_u64().unwrap_or(6000);
                let visible = self.evaluate(&format!(
                    "(() => {{ const t = document.body?.innerText || ''; let start = Math.min({offset}, t.length);\
                      const low = i => t.charCodeAt(i) >= 0xdc00 && t.charCodeAt(i) <= 0xdfff;\
                      if (start && low(start)) --start;\
                      let end = Math.min(start + {limit}, t.length);\
                      if (low(end)) --end;\
                      if (end === start && start < t.length) throw Error('limit splits a character');\
                      return {{text:t.slice(start,end), offset:start, next_offset:end < t.length ? end : null}}; }})()"
                ), deadline)?;
                format_read_page(title, &visible, preview_limit)
            }
            "screenshot" => {
                let screenshot = self.cdp(
                    "Page.captureScreenshot",
                    json!({"format":"png","captureBeyondViewport":false}),
                    true,
                    deadline,
                )?;
                let png = STANDARD
                    .decode(
                        screenshot["data"]
                            .as_str()
                            .ok_or("Chromium returned no screenshot")?,
                    )
                    .map_err(|err| err.to_string())?;
                let id = format!("shot-{}", uuid::Uuid::new_v4());
                let dir = root.join("screenshots");
                std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
                let name = format!("{id}.png");
                let path = dir.join(&name);
                std::fs::write(&path, &png).map_err(|err| err.to_string())?;
                let (store, session) =
                    attachment_scope.ok_or("no attachment session for screenshot")?;
                let record = store
                    .store_bytes(
                        session,
                        &name,
                        "image/png",
                        &png,
                        AttachmentKind::Screenshot,
                    )
                    .map_err(|err| err.to_string())?;
                Ok(
                    json!({"id":id,"path":path,"title":title,"attachment_id":record.id})
                        .to_string(),
                )
            }
            "click" | "type" => {
                // The selector is a JSON string, not executable Javascript.
                let method = if action == "click" { "click" } else { "focus" };
                let found = self.evaluate(&format!(
                    "(() => {{ const element = document.querySelector({}); if (!element || !element.getClientRects().length) return false; element.{method}(); return true; }})()",
                    args["selector"]
                ), deadline)?;
                if found != true {
                    return Err("browser selector did not match a visible element".into());
                }
                if action == "type" {
                    self.cdp(
                        "Input.insertText",
                        json!({"text":args["text"]}),
                        true,
                        deadline,
                    )?;
                }
                Ok(if action == "click" {
                    "clicked"
                } else {
                    "typed"
                }
                .into())
            }
            _ => unreachable!(),
        }
    }
}

#[cfg(all(test, unix))]
mod profile_parent_tests {
    use super::profile_parent;
    use std::path::PathBuf;

    #[test]
    fn a_long_temporary_directory_gives_way_to_tmp() {
        let long = PathBuf::from("/var/lib/entropy/scratch");
        assert_eq!(profile_parent(long), PathBuf::from("/tmp"));
        let short = PathBuf::from("/run/t");
        assert_eq!(profile_parent(short.clone()), short);
    }
}
