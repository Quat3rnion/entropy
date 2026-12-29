//! On-demand Linux helper for SSH projects: a versioned JSON request and
//! reply protocol over a generic byte stream, so the controller can drive
//! remote Files and Terminal without a network service on the remote host.
//!
//! ## Wire protocol (v1)
//!
//! One JSON object per line, each line at most [`MAX_MESSAGE_BYTES`]. A
//! request is `{"id": <u64>, "method": <string>, "params": <object>}`; a
//! reply is `{"id": <u64>, "ok": <value>}` or
//! `{"id": <u64>, "error": {"code": <string>, "message": <string>}}`. The
//! `id` of a reply echoes the request `id`; an unreadable first line replies
//! with `id` 0. Error `code` is one of the stable names `invalid_request`,
//! `unsupported_version`, `unknown_method`, `not_found`, `forbidden`,
//! `conflict`, `overloaded`, `io` or `internal`. Unknown methods are
//! rejected, so new methods only arrive with a new protocol version.
//!
//! The first request of every connection must be `hello` with params
//! `{"version": 1, "caller": <opaque string>}`. The server answers
//! `{"protocol": 1}` and refuses a mismatched version. The `caller` token is
//! fixed by the first handshake of the process and binds the terminal
//! sessions to that connection, matching the owner-bound local API; a later
//! reconnect only re-proves the version.
//!
//! ## Methods
//!
//! - `home` `{}` -> `{"home": <canonical path>}`. The remote home directory
//!   of the helper's own user, so a controller can start a browse at home
//!   without knowing the path in advance.
//! - `root.select` `{"path": <absolute path>}` -> `{"root": <opaque handle>,
//!   "path": <canonical path>, "checkout": <bool>}`. The handle is an opaque
//!   UUID, never a path. `checkout` reports whether the folder is an
//!   existing checkout (a `.git` entry). The helper never clones.
//! - `fs.list` `{"root": <handle>, "path": <rel>}` -> `{"entries": [FsEntry]}`.
//! - `fs.read` `{"root", "path"}` -> `{"text": <complete original>,
//!   "version": <revision>}`. Binary and oversize files are refused.
//! - `fs.preview` `{"root", "path"}` -> `{"text": <redacted>,
//!   "truncated": <bool>}`.
//! - `fs.save` `{"root", "path", "version", "text"}` -> `{"version":
//!   <new revision>}`. The save is an atomic versioned replace of the
//!   complete original; a stale `version` fails with `conflict`.
//! - `term.open` `{"root", "cols", "rows"}` -> `{"session": <opaque handle>}`.
//! - `term.input` `{"session", "data": <base64>}` -> `{}`.
//! - `term.resize` `{"session", "cols", "rows"}` -> `{}`.
//! - `term.poll` `{"session"}` -> `{"output": <base64>, "exited": <bool>}`.
//! - `term.close` `{"session"}` -> `{}`.
//!
//! Agent jobs are served by the [`jobs`](crate::remote_helper::jobs)
//! submodule on the same protocol: `job.start`, `job.status`, `job.cancel`
//! and `job.reconcile`, each naming a selected root. They run bounded
//! commands in per-card isolated worktrees under the project's sandbox and
//! network policy, with durable effect keys and no replay of unknown
//! effects. No HTTP route exposes them; raw execution never crosses the
//! controller API.
//!
//! Terminal handles are opaque and survive a reconnect for the process
//! lifetime; the local [`crate::server::terminals`] reaper still retires
//! idle and exited sessions. The helper process listens on a protected
//! user-local Unix socket and stays up for [`RECONNECT_WINDOW`] after the
//! last client leaves, so a reconnecting controller can resume the same
//! sessions; after that window it exits (no network service).
//!
//! ## Intentionally absent
//!
//! No controller routes, no SSH transport and no agent execution: this
//! module is the request and reply surface plus the typed client that
//! speaks it over any `Read + Write` pair. Git is served by the
//! [`git`](crate::remote_helper::git) submodule on the same protocol.

pub mod git;
pub mod jobs;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The only protocol version this build speaks.
pub const PROTOCOL_VERSION: u32 = 1;
/// How long the helper stays up after the last client disconnects.
pub const RECONNECT_WINDOW: Duration = Duration::from_secs(120);
/// Largest single request or reply line.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
/// Whole-file editing cap, matching the controller's save limit.
pub const MAX_EDIT_BYTES: usize = 4 * 1024 * 1024;
/// Redacted preview cap.
pub const PREVIEW_BYTES: usize = 65_536;
/// Distinct selected roots per helper process.
pub const MAX_ROOTS: usize = 16;
/// Longest accepted caller token.
const MAX_CALLER: usize = 64;

/// A protocol-level failure. `code` is one of the stable names documented
/// above; `message` is for logs only and may change between versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperError {
    pub code: String,
    pub message: String,
}

impl HelperError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for HelperError {}

/// One selected remote folder. `root` is the opaque handle every file and
/// terminal call takes; `checkout` reports an existing `.git` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootSelection {
    pub root: String,
    pub path: String,
    pub checkout: bool,
}

/// The complete original file text and the version to pass to a save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRead {
    pub text: String,
    pub version: String,
}

/// A bounded redacted preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub text: String,
    pub truncated: bool,
}

/// The revision of the saved file, for the next save's `version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveResult {
    pub version: String,
}

/// One poll of a terminal session. `output` holds the raw bytes read since
/// the previous poll, base64 on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalPoll {
    pub output: Vec<u8>,
    pub exited: bool,
}

#[derive(Deserialize)]
struct Request {
    id: u64,
    method: String,
    params: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    version: u32,
    caller: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectRoot {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFiles {
    root: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFile {
    root: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveFile {
    root: String,
    path: String,
    version: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalOpen {
    root: String,
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalInput {
    session: String,
    data: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalResize {
    session: String,
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalPollReq {
    session: String,
}

fn invalid(message: impl Into<String>) -> HelperError {
    HelperError::new("invalid_request", message)
}

fn not_found(message: impl Into<String>) -> HelperError {
    HelperError::new("not_found", message)
}

/// Server half of the protocol. One instance serves a whole helper process:
/// selected roots and terminal sessions persist across reconnects, and only
/// the first handshake fixes the owner.
pub struct HelperServer {
    roots: Mutex<HashMap<String, RootRecord>>,
    sessions: Mutex<HashMap<String, String>>,
    owner: Mutex<Option<String>>,
    explorer: crate::fs::FileExplorer,
    terminals: crate::server::terminals::Sessions,
    jobs: jobs::Registry,
}

/// One selected root: the canonical path and when it was last selected or
/// used. The record backs the stable-handle reuse and the bounded eviction
/// order.
struct RootRecord {
    path: PathBuf,
    last: Instant,
}

/// The reply shape every root selection returns: the stable opaque handle,
/// the canonical path and whether the folder is an existing checkout.
fn root_selection(handle: &str, path: &Path) -> Value {
    json!({
        "root": handle,
        "path": path.to_string_lossy(),
        "checkout": path.join(".git").exists(),
    })
}

impl HelperServer {
    pub fn new() -> Self {
        Self {
            roots: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            owner: Mutex::new(None),
            explorer: crate::fs::FileExplorer::new(Vec::new()),
            terminals: crate::server::terminals::Sessions::default(),
            jobs: jobs::Registry::ephemeral(),
        }
    }

    /// Serve with a caller-provided job registry, so the helper binary can
    /// hand in the durable one.
    pub fn with_jobs(jobs: jobs::Registry) -> Self {
        Self {
            roots: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            owner: Mutex::new(None),
            explorer: crate::fs::FileExplorer::new(Vec::new()),
            terminals: crate::server::terminals::Sessions::default(),
            jobs,
        }
    }

    /// True while a job is running: the binary holds the reconnect window
    /// open for the jobs grace instead of the shell window.
    pub fn jobs_pending(&self) -> bool {
        self.jobs.any_running()
    }

    /// Serve one connection until its reader reaches end of file. The first
    /// request must be a valid `hello`; every later request gets exactly one
    /// reply. A malformed line answers with `id` 0 and drops the connection.
    pub fn serve<R: Read, W: Write>(&mut self, reader: &mut R, writer: &mut W) {
        let mut reader = BufReader::new(reader);
        let first = match Self::read_message(&mut reader) {
            Ok(Some(request)) => request,
            Ok(None) => return,
            Err(err) => {
                let _ = Self::write_message(writer, &err_reply(0, &err));
                return;
            }
        };
        if first.method != "hello" {
            let _ = Self::write_message(
                writer,
                &err_reply(
                    first.id,
                    &HelperError::new("invalid_request", "the first request must be hello"),
                ),
            );
            return;
        }
        let hello: Hello = match serde_json::from_value(first.params) {
            Ok(hello) => hello,
            Err(_) => {
                let _ = Self::write_message(
                    writer,
                    &err_reply(first.id, &invalid("hello needs a version and a caller")),
                );
                return;
            }
        };
        if hello.version != PROTOCOL_VERSION {
            let _ = Self::write_message(
                writer,
                &err_reply(
                    first.id,
                    &HelperError::new(
                        "unsupported_version",
                        format!("the helper speaks protocol {PROTOCOL_VERSION}"),
                    ),
                ),
            );
            return;
        }
        if hello.caller.is_empty() || hello.caller.len() > MAX_CALLER {
            let _ = Self::write_message(
                writer,
                &err_reply(first.id, &invalid("the caller token must be 1 to 64 bytes")),
            );
            return;
        }
        {
            // The first handshake binds the owner; a reconnect only
            // re-proves the version.
            let mut owner = self.owner.lock().unwrap_or_else(|e| e.into_inner());
            if owner.is_none() {
                *owner = Some(hello.caller);
            }
        }
        let _ = Self::write_message(
            writer,
            &ok_reply(first.id, &json!({"protocol": PROTOCOL_VERSION})),
        );
        loop {
            match Self::read_message(&mut reader) {
                Ok(Some(request)) => {
                    let reply = match self.dispatch(&request.method, &request.params) {
                        Ok(result) => ok_reply(request.id, &result),
                        Err(err) => err_reply(request.id, &err),
                    };
                    if Self::write_message(writer, &reply).is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(err) => {
                    let _ = Self::write_message(writer, &err_reply(request_id_of(&err), &err));
                    return;
                }
            }
        }
    }

    fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, HelperError> {
        match method {
            "home" => {
                let home = std::env::var_os("HOME")
                    .filter(|home| !home.is_empty())
                    .ok_or_else(|| not_found("the remote home directory is unknown"))?;
                let canonical = std::fs::canonicalize(&home)
                    .map_err(|_| not_found("the remote home directory does not exist"))?;
                Ok(json!({"home": canonical.to_string_lossy()}))
            }
            "root.select" => {
                let input: SelectRoot = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                self.select_root(&input.path)
            }
            "fs.list" => {
                let input: ListFiles = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                let root = self.root_path(&input.root)?;
                let entries = self
                    .explorer
                    .list_project(&root, &input.path)
                    .map_err(fs_error)?;
                Ok(json!({"entries": entries}))
            }
            "fs.read" => {
                let input: ReadFile = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                let root = self.root_path(&input.root)?;
                let bytes = self
                    .explorer
                    .read_editable(&root, &input.path, MAX_EDIT_BYTES)
                    .map_err(fs_error)?;
                if bytes.contains(&0) {
                    return Err(invalid("the file is binary"));
                }
                let text =
                    String::from_utf8(bytes).map_err(|_| invalid("the file is not UTF-8"))?;
                Ok(json!({
                    "text": text,
                    "version": crate::types::revision_of(text.as_bytes()),
                }))
            }
            "fs.preview" => {
                let input: ReadFile = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                let root = self.root_path(&input.root)?;
                let (text, truncated) = self
                    .explorer
                    .read_project(&root, &input.path, PREVIEW_BYTES)
                    .map_err(fs_error)?;
                Ok(json!({"text": text, "truncated": truncated}))
            }
            "fs.save" => {
                let input: SaveFile = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                if input.text.len() > MAX_EDIT_BYTES {
                    return Err(invalid("the file is too large to edit"));
                }
                if input.text.contains('\0') {
                    return Err(invalid("text cannot contain NUL characters"));
                }
                let root = self.root_path(&input.root)?;
                let current = self
                    .explorer
                    .read_editable(&root, &input.path, MAX_EDIT_BYTES)
                    .map_err(fs_error)?;
                if crate::types::revision_of(&current) != input.version {
                    return Err(HelperError::new(
                        "conflict",
                        "the file changed since it was read; reload before saving",
                    ));
                }
                self.explorer
                    .write_editable(
                        &root,
                        &input.path,
                        input.text.as_bytes(),
                        Some(&input.version),
                    )
                    .map_err(fs_error)?;
                Ok(json!({"version": crate::types::revision_of(input.text.as_bytes())}))
            }
            "term.open" => {
                let input: TerminalOpen = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                if !(1..=1000).contains(&input.cols) || !(1..=1000).contains(&input.rows) {
                    return Err(invalid("cols and rows must be between 1 and 1000"));
                }
                let root = self.root_path(&input.root)?;
                let owner = self.owner()?;
                let session = self
                    .terminals
                    .open(&owner, &input.root, &root, input.cols, input.rows)
                    .map_err(|message| HelperError::new("overloaded", message))?;
                self.sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(session.clone(), input.root);
                Ok(json!({"session": session}))
            }
            "term.input" => {
                let input: TerminalInput = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&input.data)
                    .map_err(|_| invalid("data must be base64"))?;
                let (owner, root) = self.session_target(&input.session)?;
                self.terminals
                    .input(&owner, &root, &input.session, &bytes)
                    .map_err(terminal_fault)
                    .map(|()| json!({}))
            }
            "term.resize" => {
                let input: TerminalResize = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                if !(1..=1000).contains(&input.cols) || !(1..=1000).contains(&input.rows) {
                    return Err(invalid("cols and rows must be between 1 and 1000"));
                }
                let (owner, root) = self.session_target(&input.session)?;
                self.terminals
                    .resize(&owner, &root, &input.session, input.cols, input.rows)
                    .map_err(terminal_fault)
                    .map(|()| json!({}))
            }
            "term.poll" => {
                let input: TerminalPollReq = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                let (owner, root) = self.session_target(&input.session)?;
                let (output, exited) = self
                    .terminals
                    .poll(&owner, &root, &input.session)
                    .map_err(terminal_fault)?;
                Ok(json!({
                    "output": base64::engine::general_purpose::STANDARD.encode(output),
                    "exited": exited,
                }))
            }
            "term.close" => {
                let input: TerminalPollReq = serde_json::from_value(params.clone())
                    .map_err(|err| invalid(err.to_string()))?;
                let (owner, root) = self.session_target(&input.session)?;
                self.terminals
                    .close(&owner, &root, &input.session)
                    .map_err(terminal_fault)?;
                self.sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&input.session);
                Ok(json!({}))
            }
            other if other.starts_with("job.") => {
                // Every job method names a selected root; the submodule
                // parses the rest of the params.
                let root = params
                    .get("root")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("root is required"))?;
                let root = self.root_path(root)?;
                self.jobs.dispatch(&root, other, params)
            }
            other if other.starts_with("git.") => {
                // Every git method names a selected root; the submodule
                // parses the rest of the params.
                let root = params
                    .get("root")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("root is required"))?;
                let root = self.root_path(root)?;
                crate::remote_helper::git::dispatch(&root, other, params)
            }
            _ => Err(HelperError::new(
                "unknown_method",
                format!("the helper does not serve {method}"),
            )),
        }
    }

    fn select_root(&self, path: &str) -> Result<Value, HelperError> {
        if path.is_empty() || path.len() > 4096 || !path.starts_with('/') {
            return Err(invalid("an absolute path is required"));
        }
        let canonical = std::fs::canonicalize(path).map_err(|_| not_found(path))?;
        if !canonical.is_dir() {
            return Err(not_found(path));
        }
        let mut roots = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        // An already selected canonical path keeps its stable handle: every
        // call, poll included, reuses it instead of allocating a new one, so
        // repeated calls never exhaust the bound.
        if let Some((handle, record)) = roots
            .iter_mut()
            .find(|(_, record)| record.path == canonical)
        {
            record.last = Instant::now();
            return Ok(root_selection(handle, &record.path));
        }
        if roots.len() < MAX_ROOTS {
            let handle = uuid::Uuid::new_v4().to_string();
            roots.insert(
                handle.clone(),
                RootRecord {
                    path: canonical.clone(),
                    last: Instant::now(),
                },
            );
            return Ok(root_selection(&handle, &canonical));
        }
        // The bound holds: evict the least recently used root that no terminal
        // references, so browsing more than MAX_ROOTS directories keeps
        // working while live sessions keep their checkout.
        let referenced: HashSet<String> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        let victim = roots
            .iter()
            .filter(|(handle, _)| !referenced.contains(*handle))
            .min_by_key(|(_, record)| record.last)
            .map(|(handle, _)| handle.clone());
        match victim {
            Some(handle) => {
                roots.remove(&handle);
                let handle = uuid::Uuid::new_v4().to_string();
                roots.insert(
                    handle.clone(),
                    RootRecord {
                        path: canonical.clone(),
                        last: Instant::now(),
                    },
                );
                Ok(root_selection(&handle, &canonical))
            }
            None => Err(HelperError::new(
                "overloaded",
                format!("at most {MAX_ROOTS} roots are selected"),
            )),
        }
    }

    fn root_path(&self, handle: &str) -> Result<PathBuf, HelperError> {
        let mut roots = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        let record = roots
            .get_mut(handle)
            .ok_or_else(|| not_found("the root handle is not selected"))?;
        // A root in active use is the least evictable.
        record.last = Instant::now();
        Ok(record.path.clone())
    }

    /// The owner and the selected root a session belongs to.
    fn session_target(&self, session: &str) -> Result<(String, String), HelperError> {
        let root = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .cloned()
            .ok_or_else(|| not_found("the terminal is not open"))?;
        Ok((self.owner()?, root))
    }

    fn owner(&self) -> Result<String, HelperError> {
        self.owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| invalid("the connection has not handshaken"))
    }

    fn read_message<R: Read>(reader: &mut BufReader<R>) -> Result<Option<Request>, HelperError> {
        let mut line = Vec::new();
        if reader
            .by_ref()
            .take(MAX_MESSAGE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|err| HelperError::new("io", err.to_string()))?
            == 0
        {
            return Ok(None);
        }
        if line.len() > MAX_MESSAGE_BYTES || !line.ends_with(b"\n") {
            // Drain the oversized remainder so framing stays aligned.
            let mut sink = Vec::new();
            let _ = reader
                .by_ref()
                .take(MAX_MESSAGE_BYTES as u64)
                .read_until(b'\n', &mut sink);
            return Err(HelperError::new(
                "invalid_request",
                "the message exceeds the size cap",
            ));
        }
        line.truncate(line.len() - 1);
        let request: Request = serde_json::from_slice(&line)
            .map_err(|_| invalid("the line is not a valid request"))?;
        Ok(Some(request))
    }

    fn write_message<W: Write>(writer: &mut W, reply: &Value) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(reply)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))?;
        line.push(b'\n');
        writer.write_all(&line)?;
        writer.flush()
    }
}

fn ok_reply(id: u64, result: &Value) -> Value {
    json!({"id": id, "ok": result})
}

fn err_reply(id: u64, err: &HelperError) -> Value {
    json!({
        "id": id,
        "error": {"code": err.code, "message": err.message},
    })
}

fn request_id_of(_err: &HelperError) -> u64 {
    // A framing failure has no usable request id.
    0
}

fn fs_error(err: crate::fs::FsError) -> HelperError {
    match err {
        crate::fs::FsError::NotFound(_) => not_found(err.to_string()),
        crate::fs::FsError::Conflict(_) => HelperError::new("conflict", err.to_string()),
        crate::fs::FsError::Escape(_) => invalid(err.to_string()),
        other => HelperError::new("io", other.to_string()),
    }
}

fn terminal_fault(fault: crate::server::terminals::Fault) -> HelperError {
    match fault {
        crate::server::terminals::Fault::NotFound => not_found("terminal"),
        crate::server::terminals::Fault::Forbidden => {
            HelperError::new("forbidden", "terminal belongs to another caller")
        }
        crate::server::terminals::Fault::Overloaded => {
            HelperError::new("overloaded", "terminal input is queued at its cap; retry")
        }
    }
}

/// Client half of the protocol over any byte stream, such as an SSH pipe.
/// Every call is synchronous: one outstanding request at a time.
pub struct Client<R: Read, W: Write> {
    reader: BufReader<R>,
    writer: W,
    next_id: u64,
    caller: String,
    handshaken: bool,
}

impl<R: Read, W: Write> Client<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 0,
            caller: uuid::Uuid::new_v4().to_string(),
            handshaken: false,
        }
    }

    /// The mandatory first request. Fails if the helper speaks another
    /// protocol version; the generated caller token binds this connection.
    pub fn hello(&mut self) -> Result<(), HelperError> {
        let result = self.call(
            "hello",
            &json!({"version": PROTOCOL_VERSION, "caller": self.caller}),
        )?;
        self.handshaken = true;
        if result.get("protocol").and_then(Value::as_u64) != Some(PROTOCOL_VERSION as u64) {
            return Err(HelperError::new(
                "unsupported_version",
                "the hello reply does not confirm the protocol",
            ));
        }
        Ok(())
    }

    pub fn select_root(&mut self, path: &str) -> Result<RootSelection, HelperError> {
        let result = self.call("root.select", &json!({"path": path}))?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    /// The canonical remote home directory of the helper's own user.
    pub fn home(&mut self) -> Result<String, HelperError> {
        let result = self.call("home", &json!({}))?;
        result
            .get("home")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| HelperError::new("internal", "no home path"))
    }

    pub fn list_files(
        &mut self,
        root: &str,
        rel: &str,
    ) -> Result<Vec<crate::fs::FsEntry>, HelperError> {
        let result = self.call("fs.list", &json!({"root": root, "path": rel}))?;
        serde_json::from_value(result["entries"].clone())
            .map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn read_file(&mut self, root: &str, rel: &str) -> Result<FileRead, HelperError> {
        let result = self.call("fs.read", &json!({"root": root, "path": rel}))?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn preview_file(&mut self, root: &str, rel: &str) -> Result<Preview, HelperError> {
        let result = self.call("fs.preview", &json!({"root": root, "path": rel}))?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn save_file(
        &mut self,
        root: &str,
        rel: &str,
        version: &str,
        text: &str,
    ) -> Result<SaveResult, HelperError> {
        let result = self.call(
            "fs.save",
            &json!({"root": root, "path": rel, "version": version, "text": text}),
        )?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    // Git operations. Reads return the same typed rows the controller's
    // Git page renders; writes are the explicit, non-destructive set.

    pub fn git_status(&mut self, root: &str) -> Result<crate::gitlab::WorktreeStatus, HelperError> {
        let result = self.call("git.status", &json!({"root": root}))?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn git_log(
        &mut self,
        root: &str,
        branch: Option<&str>,
        first_parent: bool,
        limit: u64,
        since: Option<&str>,
    ) -> Result<crate::git_timeline::Timeline, HelperError> {
        let result = self.call(
            "git.log",
            &json!({"root": root, "branch": branch, "first_parent": first_parent, "limit": limit, "since": since}),
        )?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn git_file_history(
        &mut self,
        root: &str,
        path: &str,
        limit: u64,
    ) -> Result<Vec<crate::git_timeline::CommitRow>, HelperError> {
        let result = self.call(
            "git.file_history",
            &json!({"root": root, "path": path, "limit": limit}),
        )?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn git_branches(
        &mut self,
        root: &str,
    ) -> Result<Vec<crate::git_timeline::BranchRow>, HelperError> {
        let result = self.call("git.branches", &json!({"root": root}))?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn git_commit_diff(
        &mut self,
        root: &str,
        sha: &str,
    ) -> Result<crate::remote_helper::git::CommitDiff, HelperError> {
        let result = self.call("git.commit", &json!({"root": root, "sha": sha}))?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn git_stashes(
        &mut self,
        root: &str,
    ) -> Result<Vec<crate::git_timeline::StashRow>, HelperError> {
        let result = self.call("git.stashes", &json!({"root": root}))?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn git_create_branch(&mut self, root: &str, name: &str) -> Result<(), HelperError> {
        self.call("git.branch.create", &json!({"root": root, "name": name}))?;
        Ok(())
    }

    pub fn git_checkout_new_branch(&mut self, root: &str, name: &str) -> Result<(), HelperError> {
        self.call(
            "git.branch.checkout_new",
            &json!({"root": root, "name": name}),
        )?;
        Ok(())
    }

    pub fn git_checkout_branch(&mut self, root: &str, name: &str) -> Result<(), HelperError> {
        self.call("git.branch.checkout", &json!({"root": root, "name": name}))?;
        Ok(())
    }

    pub fn git_delete_branch(&mut self, root: &str, name: &str) -> Result<(), HelperError> {
        self.call("git.branch.delete", &json!({"root": root, "name": name}))?;
        Ok(())
    }

    pub fn git_stash_push(&mut self, root: &str, message: &str) -> Result<(), HelperError> {
        self.call("git.stash.push", &json!({"root": root, "message": message}))?;
        Ok(())
    }

    pub fn git_stash_apply(&mut self, root: &str, index: u64) -> Result<(), HelperError> {
        self.call("git.stash.apply", &json!({"root": root, "index": index}))?;
        Ok(())
    }

    pub fn git_stash_pop(&mut self, root: &str, index: u64) -> Result<(), HelperError> {
        self.call("git.stash.pop", &json!({"root": root, "index": index}))?;
        Ok(())
    }

    pub fn git_stash_drop(&mut self, root: &str, index: u64) -> Result<(), HelperError> {
        self.call("git.stash.drop", &json!({"root": root, "index": index}))?;
        Ok(())
    }

    /// Clone a validated URL into a new folder under the selected parent,
    /// with an optional scoped HTTPS credential for this exact URL. The
    /// token reaches only the Git child environment and never persists.
    /// Returns the canonical path of the new checkout.
    pub fn git_clone(
        &mut self,
        root: &str,
        url: &str,
        name: Option<&str>,
        credential: Option<&crate::remote_helper::git::HttpsCredential>,
    ) -> Result<String, HelperError> {
        let result = self.call(
            "git.clone",
            &json!({"root": root, "url": url, "name": name, "credential": credential}),
        )?;
        result
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| HelperError::new("internal", "no clone path"))
    }

    /// Fetch from a validated URL inside the selected checkout, with an
    /// optional scoped HTTPS credential for this exact URL.
    pub fn git_fetch(
        &mut self,
        root: &str,
        url: &str,
        credential: Option<&crate::remote_helper::git::HttpsCredential>,
    ) -> Result<(), HelperError> {
        self.call(
            "git.fetch",
            &json!({"root": root, "url": url, "credential": credential}),
        )?;
        Ok(())
    }

    /// Push one exact ref to a validated URL, with an optional scoped
    /// HTTPS credential. The ref is the controller's decision; the remote
    /// host cannot widen it.
    pub fn git_push(
        &mut self,
        root: &str,
        url: &str,
        reference: &str,
        credential: Option<&crate::remote_helper::git::HttpsCredential>,
    ) -> Result<(), HelperError> {
        self.call(
            "git.push",
            &json!({"root": root, "url": url, "ref": reference, "credential": credential}),
        )?;
        Ok(())
    }

    /// Create a bounded bundle of one exact ref inside the selected
    /// checkout and return the bytes, for the controller-signed push path.
    pub fn git_bundle_create(
        &mut self,
        root: &str,
        reference: &str,
    ) -> Result<Vec<u8>, HelperError> {
        let result = self.call(
            "git.bundle_create",
            &json!({"root": root, "ref": reference}),
        )?;
        let text = result
            .get("bundle")
            .and_then(Value::as_str)
            .ok_or_else(|| HelperError::new("internal", "no bundle in the reply"))?;
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(|err| HelperError::new("internal", err.to_string()))
    }

    /// Upload one transient bundle to an absolute canonical path inside
    /// the selected root, for the controller-signed fetch/clone path.
    pub fn git_bundle_upload(
        &mut self,
        root: &str,
        path: &str,
        data: &[u8],
    ) -> Result<(), HelperError> {
        self.call(
            "git.bundle_upload",
            &json!({
                "root": root,
                "path": path,
                "data": base64::engine::general_purpose::STANDARD.encode(data),
            }),
        )?;
        Ok(())
    }

    /// Fetch the selected checkout from an uploaded controller bundle with
    /// the refspec the controller chose.
    pub fn git_bundle_fetch(
        &mut self,
        root: &str,
        bundle: &str,
        refspec: &str,
    ) -> Result<(), HelperError> {
        self.call(
            "git.bundle_fetch",
            &json!({"root": root, "bundle": bundle, "refspec": refspec}),
        )?;
        Ok(())
    }

    /// Clone from an uploaded controller bundle into a new folder under the
    /// selected parent; the helper removes the transient bundle afterwards.
    /// Returns the canonical path of the new checkout.
    pub fn git_bundle_clone(
        &mut self,
        root: &str,
        bundle: &str,
        name: &str,
    ) -> Result<String, HelperError> {
        let result = self.call(
            "git.bundle_clone",
            &json!({"root": root, "bundle": bundle, "name": name}),
        )?;
        result
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| HelperError::new("internal", "no clone path"))
    }

    /// Initialize a new repository in a named folder under the parent.
    pub fn git_init(&mut self, root: &str, name: &str) -> Result<String, HelperError> {
        let result = self.call("git.init", &json!({"root": root, "name": name}))?;
        result
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| HelperError::new("internal", "no init path"))
    }

    pub fn open_terminal(
        &mut self,
        root: &str,
        cols: u16,
        rows: u16,
    ) -> Result<String, HelperError> {
        let result = self.call(
            "term.open",
            &json!({"root": root, "cols": cols, "rows": rows}),
        )?;
        result
            .get("session")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| HelperError::new("internal", "no session handle"))
    }

    pub fn input_terminal(&mut self, session: &str, bytes: &[u8]) -> Result<(), HelperError> {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        self.call("term.input", &json!({"session": session, "data": data}))?;
        Ok(())
    }

    pub fn resize_terminal(
        &mut self,
        session: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(), HelperError> {
        self.call(
            "term.resize",
            &json!({"session": session, "cols": cols, "rows": rows}),
        )?;
        Ok(())
    }

    pub fn poll_terminal(&mut self, session: &str) -> Result<TerminalPoll, HelperError> {
        let result = self.call("term.poll", &json!({"session": session}))?;
        let output = result
            .get("output")
            .and_then(Value::as_str)
            .and_then(|text| base64::engine::general_purpose::STANDARD.decode(text).ok())
            .ok_or_else(|| HelperError::new("internal", "no output"))?;
        Ok(TerminalPoll {
            output,
            exited: result
                .get("exited")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    pub fn close_terminal(&mut self, session: &str) -> Result<(), HelperError> {
        self.call("term.close", &json!({"session": session}))?;
        Ok(())
    }

    // Agent jobs. Starts are deduplicated by a stable effect key: a retry
    // returns the existing record with `replay: true` instead of running the
    // command again. Status polls return the bounded output tail and the
    // runner heartbeat; reconcile reports the durable outcome of one key
    // so a dropped connection never triggers an unknown-effect replay.

    pub fn job_start(
        &mut self,
        root: &str,
        card: &str,
        program: &str,
        args: &[String],
        options: &jobs::JobOptions,
    ) -> Result<jobs::JobLaunch, HelperError> {
        let mut params = serde_json::to_value(options)
            .map_err(|err| HelperError::new("internal", err.to_string()))?;
        params["root"] = json!(root);
        params["card"] = json!(card);
        params["program"] = json!(program);
        params["args"] = json!(args);
        let result = self.call("job.start", &params)?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn job_status(&mut self, root: &str, job: &str) -> Result<jobs::JobStatus, HelperError> {
        let result = self.call("job.status", &json!({"root": root, "job": job}))?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    pub fn job_cancel(&mut self, root: &str, job: &str) -> Result<(), HelperError> {
        self.call("job.cancel", &json!({"root": root, "job": job}))?;
        Ok(())
    }

    pub fn job_reconcile(
        &mut self,
        root: &str,
        effect_key: &str,
    ) -> Result<jobs::ReconcileReport, HelperError> {
        let result = self.call(
            "job.reconcile",
            &json!({"root": root, "effect_key": effect_key}),
        )?;
        serde_json::from_value(result).map_err(|err| HelperError::new("internal", err.to_string()))
    }

    fn call(&mut self, method: &str, params: &Value) -> Result<Value, HelperError> {
        if !self.handshaken && method != "hello" {
            return Err(invalid("call hello before any other request"));
        }
        self.next_id += 1;
        let request = json!({"id": self.next_id, "method": method, "params": params});
        let mut line = serde_json::to_vec(&request)
            .map_err(|err| HelperError::new("internal", err.to_string()))?;
        line.push(b'\n');
        self.writer
            .write_all(&line)
            .map_err(|err| HelperError::new("io", err.to_string()))?;
        self.writer
            .flush()
            .map_err(|err| HelperError::new("io", err.to_string()))?;
        let mut reply = Vec::new();
        if self
            .reader
            .by_ref()
            .take(MAX_MESSAGE_BYTES as u64 + 1)
            .read_until(b'\n', &mut reply)
            .map_err(|err| HelperError::new("io", err.to_string()))?
            == 0
        {
            return Err(HelperError::new("io", "the helper closed the connection"));
        }
        if reply.len() > MAX_MESSAGE_BYTES || !reply.ends_with(b"\n") {
            return Err(HelperError::new("io", "the reply exceeds the size cap"));
        }
        reply.truncate(reply.len() - 1);
        let reply: Value = serde_json::from_slice(&reply)
            .map_err(|_| HelperError::new("io", "the reply is not valid JSON"))?;
        if let Some(error) = reply.get("error") {
            let code = error["code"].as_str().unwrap_or("internal").to_owned();
            let message = error["message"].as_str().unwrap_or("").to_owned();
            return Err(HelperError { code, message });
        }
        reply
            .get("ok")
            .cloned()
            .ok_or_else(|| HelperError::new("io", "the reply carries no result"))
    }
}

/// The protected user-local socket path: one per user, under the runtime
/// directory when present, else under the home config directory.
pub fn socket_path() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("entropy-ssh-helper")
        .join(format!("helper-{}.sock", user_id()))
}

#[cfg(unix)]
fn user_id() -> u32 {
    // SAFETY: getuid is a plain syscall with no ownership.
    unsafe { libc::getuid() }
}

#[cfg(not(unix))]
fn user_id() -> u32 {
    0
}

/// Bind the helper socket at `path`, creating its parent with owner-only
/// permissions and the socket itself at mode 0600. A stale socket file is
/// removed; a live one fails with `AlreadyExists`.
#[cfg(unix)]
pub fn bind_listener(path: &Path) -> std::io::Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "a helper is already listening",
        ));
    }
    let _ = std::fs::remove_file(path);
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Copy bytes from one stream to another until the source ends or the sink
/// refuses. Used for the reconnect proxy between a fresh stdio pipe and the
/// live helper socket, one direction per call.
pub fn pump<R: Read + Send + 'static, W: Write + Send + 'static>(mut source: R, mut sink: W) {
    let mut buffer = [0u8; 65_536];
    loop {
        match source.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) if sink.write_all(&buffer[..count]).is_err() => break,
            Ok(_) => {}
        }
    }
}

/// Half-close the write side of a proxy socket connection: the live helper
/// then sees end of input and retires the connection, even though the proxy
/// still holds a read half. Used when a forwarded stdio pipe ends, so the
/// live helper never waits forever for requests that cannot arrive.
#[cfg(unix)]
pub fn half_close_write(connection: &std::os::unix::net::UnixStream) {
    use std::net::Shutdown;
    let _ = connection.shutdown(Shutdown::Write);
}

/// Forward one stdio pipe to a live helper socket connection in the proxy
/// process: requests flow in on `input`, replies flow out on `output`, and
/// when the input ends the socket is half-closed so the live helper sees end
/// of input and retires the connection instead of deadlocking on it. The
/// proxy returns once both directions have ended.
#[cfg(unix)]
pub fn proxy_stdio<R: Read + Send + 'static, W: Write + Send + 'static>(
    input: R,
    connection: std::os::unix::net::UnixStream,
    output: W,
) {
    let forward = match connection.try_clone() {
        Ok(forward) => forward,
        Err(err) => {
            eprintln!("entropy-ssh-helper: cannot split the proxy socket: {err}");
            return;
        }
    };
    let reader = match connection.try_clone() {
        Ok(reader) => reader,
        Err(err) => {
            eprintln!("entropy-ssh-helper: cannot split the proxy socket: {err}");
            return;
        }
    };
    std::thread::scope(|scope| {
        scope.spawn(move || {
            pump(input, forward);
            half_close_write(&connection);
        });
        scope.spawn(move || pump(reader, output));
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::thread::JoinHandle;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("entropy-helper-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Serve one connection on a thread; the handle lets the test drop the
    /// client and wait for the server to see end of file.
    fn serve_on_thread(mut server: HelperServer, mut stream: UnixStream) -> JoinHandle<()> {
        std::thread::spawn(move || {
            let mut reader = stream.try_clone().unwrap();
            server.serve(&mut reader, &mut stream);
        })
    }

    fn connected() -> (Client<UnixStream, UnixStream>, JoinHandle<()>) {
        let (client_side, server_side) = UnixStream::pair().unwrap();
        let server = serve_on_thread(HelperServer::new(), server_side);
        let mut client = Client::new(client_side.try_clone().unwrap(), client_side);
        client.hello().unwrap();
        (client, server)
    }

    #[test]
    fn hello_negotiates_the_version_and_rejects_anything_else() {
        let (a, server_side) = UnixStream::pair().unwrap();
        let handle = serve_on_thread(HelperServer::new(), server_side);
        let mut client = Client::new(a.try_clone().unwrap(), a);
        // A non-hello first request is refused.
        let err = client
            .call("fs.list", &json!({"root": "x", "path": ""}))
            .unwrap_err();
        assert_eq!(err.code, "invalid_request");
        drop(client);
        handle.join().unwrap();

        // A wrong version fails with the stable code.
        let (a, server_side) = UnixStream::pair().unwrap();
        let handle = serve_on_thread(HelperServer::new(), server_side);
        let mut client = Client::new(a.try_clone().unwrap(), a);
        client.next_id += 1;
        let request = json!({"id": client.next_id, "method": "hello",
            "params": {"version": PROTOCOL_VERSION + 1, "caller": "unit"}});
        let mut line = serde_json::to_vec(&request).unwrap();
        line.push(b'\n');
        client.writer.write_all(&line).unwrap();
        client.writer.flush().unwrap();
        let mut reply = Vec::new();
        client.reader.read_until(b'\n', &mut reply).unwrap();
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(reply["error"]["code"], "unsupported_version");
        drop(client);
        handle.join().unwrap();

        // The typed hello succeeds and confirms the protocol.
        let (client, handle) = connected();
        drop(client);
        handle.join().unwrap();
    }

    #[test]
    fn calls_before_hello_are_refused_locally() {
        let (client_side, server_side) = UnixStream::pair().unwrap();
        let handle = serve_on_thread(HelperServer::new(), server_side);
        let mut client = Client::new(client_side.try_clone().unwrap(), client_side);
        let err = client.select_root("/").unwrap_err();
        assert_eq!(err.code, "invalid_request");
        drop(client);
        handle.join().unwrap();
    }

    #[test]
    fn home_reports_the_canonical_remote_home() {
        let (client_side, server_side) = UnixStream::pair().unwrap();
        let handle = serve_on_thread(HelperServer::new(), server_side);
        let mut client = Client::new(client_side.try_clone().unwrap(), client_side);
        client.hello().unwrap();
        let home = std::env::var("HOME").expect("HOME is set");
        assert_eq!(
            client.home().unwrap(),
            std::fs::canonicalize(&home).unwrap().to_string_lossy()
        );
        drop(client);
        handle.join().unwrap();
    }

    #[test]
    fn unknown_methods_are_rejected() {
        let (mut client, handle) = connected();
        let err = client.call("fs.destroy", &json!({})).unwrap_err();
        assert_eq!(err.code, "unknown_method");
        drop(client);
        handle.join().unwrap();
    }

    #[test]
    fn root_select_is_opaque_and_reports_existing_checkouts() {
        let (mut client, handle) = connected();
        let dir = scratch();
        std::fs::create_dir(dir.join(".git")).unwrap();
        let selection = client.select_root(dir.to_str().unwrap()).unwrap();
        assert_ne!(selection.root, dir.to_string_lossy().to_string());
        assert!(uuid::Uuid::parse_str(&selection.root).is_ok());
        assert_eq!(
            selection.path,
            dir.canonicalize().unwrap().to_string_lossy()
        );
        assert!(selection.checkout);

        let plain = scratch();
        let selection = client.select_root(plain.to_str().unwrap()).unwrap();
        assert!(!selection.checkout);

        // Relative, missing and file targets are refused.
        assert_eq!(
            client.select_root("relative").unwrap_err().code,
            "invalid_request"
        );
        assert_eq!(
            client.select_root("/no/such/folder").unwrap_err().code,
            "not_found"
        );

        // An unselected handle never resolves.
        let err = client.list_files("not-a-handle", "").unwrap_err();
        assert_eq!(err.code, "not_found");
        drop(client);
        handle.join().unwrap();
    }

    #[test]
    fn select_root_reuses_one_handle_per_canonical_path() {
        let (mut client, handle) = connected();
        let dir = scratch();
        let first = client.select_root(dir.to_str().unwrap()).unwrap();
        // Repeated selection, poll after poll: the canonical path keeps one
        // stable handle and never allocates a new one.
        for _ in 0..(MAX_ROOTS * 2) {
            let again = client.select_root(dir.to_str().unwrap()).unwrap();
            assert_eq!(again.root, first.root, "the handle must stay stable");
        }
        drop(client);
        handle.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn select_root_stays_bounded_and_evicts_only_unreferenced_roots() {
        let (mut client, server) = connected();
        let parent = scratch();
        let mut roots = Vec::new();
        for index in 0..MAX_ROOTS {
            let dir = parent.join(format!("d{index}"));
            std::fs::create_dir(&dir).unwrap();
            roots.push(client.select_root(dir.to_str().unwrap()).unwrap());
        }
        // The bound is full: a new path evicts the least recently used root.
        let fresh = parent.join("fresh");
        std::fs::create_dir(&fresh).unwrap();
        client.select_root(fresh.to_str().unwrap()).unwrap();
        let err = client.list_files(&roots[0].root, "").unwrap_err();
        assert_eq!(err.code, "not_found", "the evicted root must not resolve");

        // A terminal-referenced root survives eviction pressure, so browsing
        // more than MAX_ROOTS directories never breaks a live session.
        let held = roots[MAX_ROOTS - 1].clone();
        let session = client.open_terminal(&held.root, 80, 24).unwrap();
        for index in 0..MAX_ROOTS {
            let dir = parent.join(format!("x{index}"));
            std::fs::create_dir(&dir).unwrap();
            client.select_root(dir.to_str().unwrap()).unwrap();
        }
        assert!(
            client.list_files(&held.root, "").is_ok(),
            "a referenced root must never be evicted"
        );
        let _ = client.close_terminal(&session);
        drop(client);
        server.join().unwrap();
        std::fs::remove_dir_all(&parent).ok();
    }

    #[test]
    fn terminal_state_survives_repeated_disconnect_and_reconnect() {
        let server = std::sync::Arc::new(std::sync::Mutex::new(HelperServer::new()));
        let mut session: Option<String> = None;
        let mut server_threads = Vec::new();
        for round in 0..3 {
            let (client_side, server_side) = UnixStream::pair().unwrap();
            let server = std::sync::Arc::clone(&server);
            server_threads.push(std::thread::spawn(move || {
                let mut reader = server_side.try_clone().unwrap();
                let mut writer = server_side;
                let mut guard = server.lock().unwrap_or_else(|err| err.into_inner());
                guard.serve(&mut reader, &mut writer);
            }));
            let mut client = Client::new(client_side.try_clone().unwrap(), client_side);
            // Every reconnect is a fresh caller token; the handshake only
            // re-proves the version and never rebinds the owner.
            client.hello().unwrap();
            if round == 0 {
                let dir = scratch();
                let root = client.select_root(dir.to_str().unwrap()).unwrap().root;
                session = Some(client.open_terminal(&root, 80, 24).unwrap());
            } else {
                let session = session.as_ref().unwrap();
                // The session survives the disconnect: the poll still
                // answers and input still reaches the shell.
                assert!(
                    client.poll_terminal(session).is_ok(),
                    "the session must survive a reconnect"
                );
                client.input_terminal(session, b"true\n").unwrap();
            }
            drop(client);
        }
        for thread in server_threads {
            thread.join().unwrap();
        }
    }

    #[test]
    fn proxy_stdio_forwards_both_directions_and_half_closes_on_input_end() {
        use std::io::{BufRead, Write};
        let (proxy_side, mut helper_side) = UnixStream::pair().unwrap();
        // The fake helper: read one request line, reply, then read until the
        // proxy's half-close delivers end of input.
        let helper = std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(helper_side.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "one request\n");
            helper_side.write_all(b"{\"ok\":1}\n").unwrap();
            helper_side.flush().unwrap();
            let mut rest = Vec::new();
            // read_to_end returning proves the half-close reached the
            // helper instead of deadlocking on the cloned socket.
            reader.read_to_end(&mut rest).unwrap();
            rest
        });
        struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink_for_proxy = std::sync::Arc::clone(&sink);
        let proxy = std::thread::spawn(move || {
            proxy_stdio(&b"one request\n"[..], proxy_side, Sink(sink_for_proxy));
        });
        proxy.join().unwrap();
        assert_eq!(*sink.lock().unwrap(), b"{\"ok\":1}\n");
        let rest = helper.join().unwrap();
        assert!(rest.is_empty());
    }

    #[test]
    fn file_roundtrip_lists_reads_previews_and_saves_atomically() {
        let (mut client, handle) = connected();
        let dir = scratch();
        std::fs::write(dir.join("note.txt"), "original\n").unwrap();
        let root = client.select_root(dir.to_str().unwrap()).unwrap().root;

        let entries = client.list_files(&root, "").unwrap();
        assert!(entries.iter().any(|entry| entry.name == "note.txt"));

        let read = client.read_file(&root, "note.txt").unwrap();
        assert_eq!(read.text, "original\n");

        let preview = client.preview_file(&root, "note.txt").unwrap();
        assert!(!preview.truncated);
        assert_eq!(preview.text, "original\n");

        let saved = client
            .save_file(&root, "note.txt", &read.version, "updated\n")
            .unwrap();
        assert_eq!(saved.version, crate::types::revision_of(b"updated\n"));
        assert_eq!(
            std::fs::read_to_string(dir.join("note.txt")).unwrap(),
            "updated\n"
        );
        // No temporary file survives the atomic replace.
        assert!(!dir.join("note.txt").exists() || dir.join("note.txt").is_file());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with(".entropy-edit-"))
            .collect();
        assert!(leftovers.is_empty());

        drop(client);
        handle.join().unwrap();
    }

    #[test]
    fn a_stale_version_conflicts_and_the_original_survives() {
        let (mut client, handle) = connected();
        let dir = scratch();
        std::fs::write(dir.join("note.txt"), "original\n").unwrap();
        let root = client.select_root(dir.to_str().unwrap()).unwrap().root;
        let read = client.read_file(&root, "note.txt").unwrap();
        std::fs::write(dir.join("note.txt"), "changed elsewhere\n").unwrap();
        let err = client
            .save_file(&root, "note.txt", &read.version, "my version\n")
            .unwrap_err();
        assert_eq!(err.code, "conflict");
        assert_eq!(
            std::fs::read_to_string(dir.join("note.txt")).unwrap(),
            "changed elsewhere\n"
        );
        drop(client);
        handle.join().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn preview_caps_and_redacts() {
        let (mut client, handle) = connected();
        let dir = scratch();
        let big = "x".repeat(PREVIEW_BYTES + 100);
        std::fs::write(
            dir.join("big.txt"),
            format!("token=sk-secret-value-here\n{big}"),
        )
        .unwrap();
        let root = client.select_root(dir.to_str().unwrap()).unwrap().root;
        let preview = client.preview_file(&root, "big.txt").unwrap();
        assert!(preview.truncated);
        assert!(preview.text.len() <= PREVIEW_BYTES);
        assert!(!preview.text.contains("sk-secret-value-here"));
        drop(client);
        handle.join().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_socket_is_owner_only_and_replaces_stale_files() {
        let dir = scratch();
        let path = dir.join("helper.sock");
        std::fs::write(&path, b"stale").unwrap();
        let listener = bind_listener(&path).unwrap();
        use std::os::unix::fs::MetadataExt;
        let mode = std::fs::metadata(&path).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let parent = std::fs::metadata(path.parent().unwrap()).unwrap().mode() & 0o777;
        assert_eq!(parent, 0o700);
        // A second bind while live fails.
        assert!(bind_listener(&path).is_err());
        drop(listener);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_socket_path_is_user_scoped() {
        let path = socket_path();
        assert!(path.to_string_lossy().ends_with(".sock"));
        assert!(path
            .to_string_lossy()
            .contains(&format!("helper-{}", user_id())));
    }
}
