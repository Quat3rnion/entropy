//! Language Server Protocol support for agent diagnostics.
//!
//! A diagnostics-only LSP client per project directory: stdio JSON-RPC with
//! Content-Length framing, full-document sync, and a per-URI diagnostics
//! cache. The controller decides trust; a server is only started for a
//! language whose operator enabled it, and never installed implicitly.
//!
//! One server process is kept alive per (workspace, language) and reused
//! across calls until it idles out, so a slow first analysis (rust-analyzer's
//! cargo check) progresses between calls instead of restarting from zero on
//! every request. Server->client requests (workDoneProgress, diagnostic
//! refresh) are answered so the server never stalls waiting for us.
//!
//! Honest states: `ok` (diagnostics received, or the server finished its
//! analysis and published an empty set), `pending` (analysis had not
//! finished inside the wait: still indexing, retry later) and error states
//! for `unavailable` (no server for this language or disabled) and
//! `failed` (server could not start or died). The tool never reports "clean"
//! just because nothing arrived: an empty publication before the server's
//! background check finishes is not a result.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};
use url::Url;

const INIT_TIMEOUT: Duration = Duration::from_secs(45);
/// Default wait for one diagnostics call. Slow hosts can raise it with
/// `ENTROPY_LSP_DIAGNOSTIC_TIMEOUT_SECS`; the wait is honest either way.
const DIAGNOSTIC_WAIT: Duration = Duration::from_secs(6);
/// A cached server that sees no call for this long is shut down.
const SERVER_IDLE_TTL: Duration = Duration::from_secs(60);
/// Cap on cached servers, so a long-lived controller does not accumulate one
/// process per workspace it ever touched.
const MAX_CACHED_SERVERS: usize = 4;
const REAPER_INTERVAL: Duration = Duration::from_secs(5);
/// rust-analyzer reports its background check (cargo check) as work-done
/// progress under this token prefix; the matching `end` means the analysis
/// finished and the published set is a result, not an early empty set.
const FLYCHECK_PROGRESS_PREFIX: &str = "rust-analyzer/flycheck/";
const MAX_DIAGNOSTICS: usize = 100;
const FRAME_CAP: usize = 8 * 1024 * 1024;

/// One language's server configuration, declarative so the settings UI can
/// render it. `install` is shown to the operator as a command to run on the
/// controller host; the controller never runs it implicitly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageServer {
    pub language: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Command an operator can run to install the server on the host.
    pub install_hint: String,
    /// External toolchain the server needs to be useful, stated plainly.
    #[serde(default)]
    pub prerequisite: String,
}

/// The registry: canonical server per language, install route and the
/// external prerequisite if any. Sourced from the Helix server guide and
/// upstream docs; install hints assume a Linux host and name the package
/// source so an operator can adapt them.
pub fn registry() -> Vec<LanguageServer> {
    vec![
        LanguageServer {
            language: "rust".into(),
            command: "rust-analyzer".into(),
            args: vec![],
            install_hint: "rustup component add rust-analyzer".into(),
            prerequisite: "a Rust toolchain for the project (cargo)".into(),
        },
        LanguageServer {
            language: "typescript".into(),
            command: "typescript-language-server".into(),
            args: vec!["--stdio".into()],
            install_hint: "npm install -g typescript-language-server typescript".into(),
            prerequisite: "Node.js and a TypeScript version resolvable from the project".into(),
        },
        LanguageServer {
            language: "javascript".into(),
            command: "typescript-language-server".into(),
            args: vec!["--stdio".into()],
            install_hint: "npm install -g typescript-language-server typescript".into(),
            prerequisite: "Node.js and a TypeScript version resolvable from the project".into(),
        },
        LanguageServer {
            language: "python".into(),
            command: "pyright-langserver".into(),
            args: vec!["--stdio".into()],
            install_hint: "npm install -g pyright".into(),
            prerequisite: "the Python environment the project uses".into(),
        },
        LanguageServer {
            language: "go".into(),
            command: "gopls".into(),
            args: vec![],
            install_hint: "go install golang.org/x/tools/gopls@latest".into(),
            prerequisite: "the Go toolchain and the project's modules".into(),
        },
        LanguageServer {
            language: "c".into(),
            command: "clangd".into(),
            args: vec![],
            install_hint: "apt install clangd (or your platform's LLVM package)".into(),
            prerequisite: "compile_commands.json in the project for accurate results".into(),
        },
        LanguageServer {
            language: "cpp".into(),
            command: "clangd".into(),
            args: vec![],
            install_hint: "apt install clangd (or your platform's LLVM package)".into(),
            prerequisite: "compile_commands.json in the project for accurate results".into(),
        },
        LanguageServer {
            language: "shell".into(),
            command: "bash-language-server".into(),
            args: vec!["start".into()],
            install_hint: "npm install -g bash-language-server".into(),
            prerequisite: "ShellCheck on PATH for lint diagnostics".into(),
        },
        LanguageServer {
            language: "lua".into(),
            command: "lua-language-server".into(),
            args: vec![],
            install_hint: "download a release from the LuaLS project, or use your package manager"
                .into(),
            prerequisite: String::new(),
        },
        LanguageServer {
            language: "html".into(),
            command: "vscode-html-language-server".into(),
            args: vec!["--stdio".into()],
            install_hint: "npm install -g vscode-langservers-extracted".into(),
            prerequisite: "Node.js".into(),
        },
        LanguageServer {
            language: "css".into(),
            command: "vscode-css-language-server".into(),
            args: vec!["--stdio".into()],
            install_hint: "npm install -g vscode-langservers-extracted".into(),
            prerequisite: "Node.js".into(),
        },
        LanguageServer {
            language: "json".into(),
            command: "vscode-json-language-server".into(),
            args: vec!["--stdio".into()],
            install_hint: "npm install -g vscode-langservers-extracted".into(),
            prerequisite: "Node.js".into(),
        },
        LanguageServer {
            language: "yaml".into(),
            command: "yaml-language-server".into(),
            args: vec!["--stdio".into()],
            install_hint: "npm install -g yaml-language-server".into(),
            prerequisite: "Node.js".into(),
        },
    ]
}

/// Operators can override the binary path per language; stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageOverride {
    pub language: String,
    pub command: Option<String>,
    pub enabled: bool,
}

#[derive(Debug)]
pub struct LspSettings {
    conn: Mutex<rusqlite::Connection>,
}

impl LspSettings {
    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = rusqlite::Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS lsp_overrides (
                 language TEXT PRIMARY KEY, command TEXT, enabled INTEGER NOT NULL
             );",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::open(Path::new(":memory:"))
    }

    pub fn overrides(&self) -> Result<Vec<LanguageOverride>, String> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT language, command, enabled FROM lsp_overrides ORDER BY language")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(LanguageOverride {
                    language: row.get(0)?,
                    command: row.get(1)?,
                    enabled: row.get::<_, i64>(2)? != 0,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn set_override(&self, value: &LanguageOverride) -> Result<(), String> {
        let known = registry()
            .iter()
            .any(|server| server.language == value.language);
        if !known {
            return Err(format!("unknown language '{}'", value.language));
        }
        // An empty or blank command clears the override: resolution falls
        // back to the registry default instead of saving a path that never
        // resolves.
        let command = value
            .command
            .as_deref()
            .map(str::trim)
            .filter(|command| !command.is_empty())
            .map(str::to_string);
        self.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO lsp_overrides (language, command, enabled) VALUES (?1, ?2, ?3)
                 ON CONFLICT(language) DO UPDATE SET command=excluded.command, enabled=excluded.enabled",
                rusqlite::params![value.language, command, value.enabled as i64],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Effective server config for a language: override wins, else registry.
    pub fn effective(&self, language: &str) -> Option<(LanguageServer, LanguageOverride)> {
        let overrides = self.overrides().unwrap_or_default();
        let over = overrides
            .iter()
            .find(|value| value.language == language)
            .cloned();
        if let Some(over) = &over {
            if !over.enabled {
                return None;
            }
        }
        let server = registry()
            .into_iter()
            .find(|server| server.language == language)?;
        Some((
            server,
            over.unwrap_or(LanguageOverride {
                language: language.to_string(),
                command: None,
                enabled: true,
            }),
        ))
    }

    /// Resolve the command to run: the override path or PATH lookup.
    pub fn resolve_command(&self, language: &str) -> Result<(LanguageServer, PathBuf), LspError> {
        let (server, over) = self
            .effective(language)
            .ok_or(LspError::Unavailable(language.to_string()))?;
        let configured = over
            .command
            .clone()
            .unwrap_or_else(|| server.command.clone());
        let resolved = which(&configured).map_err(|issue| match issue {
            LookupIssue::Missing => LspError::Missing(server.clone()),
            LookupIssue::PermissionDenied => LspError::CommandPermissionDenied(configured),
            LookupIssue::NotExecutable => LspError::CommandNotExecutable(configured),
        })?;
        Ok((server, resolved))
    }
}

#[derive(Clone, Copy)]
enum LookupIssue {
    Missing,
    PermissionDenied,
    NotExecutable,
}

fn check_executable(path: &Path) -> Result<(), LookupIssue> {
    let metadata = path.metadata().map_err(|error| {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            LookupIssue::PermissionDenied
        } else {
            LookupIssue::Missing
        }
    })?;
    if !metadata.is_file() {
        return Err(LookupIssue::NotExecutable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(LookupIssue::NotExecutable);
        }
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{accessat, Access, AtFlags, CWD};
        accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS)
            .map_err(|_| LookupIssue::NotExecutable)?;
    }
    #[cfg(target_os = "android")]
    {
        // Android's app process uses its app UID and does not support AT_EACCESS.
        use rustix::fs::{access, Access};
        access(path, Access::EXEC_OK).map_err(|_| LookupIssue::NotExecutable)?;
    }
    Ok(())
}

/// Look up a runnable file without launching it. An inaccessible entry
/// must not hide a usable copy later on PATH.
fn which(command: &str) -> Result<PathBuf, LookupIssue> {
    let path = PathBuf::from(command);
    if command.contains('/') || path.is_absolute() {
        check_executable(&path)?;
        return Ok(path);
    }
    let mut issue = LookupIssue::Missing;
    let paths = std::env::var_os("PATH").ok_or(issue)?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(command);
        match check_executable(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(LookupIssue::Missing) => {}
            Err(problem) if matches!(issue, LookupIssue::Missing) => issue = problem,
            Err(_) => {}
        }
    }
    Err(issue)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspError {
    Unavailable(String),
    Missing(LanguageServer),
    CommandPermissionDenied(String),
    CommandNotExecutable(String),
    Spawn(String),
    Protocol(String),
    Timeout(String),
    NoDirectory,
}

impl std::fmt::Display for LspError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(lang) => {
                write!(f, "no language server is configured for {lang}")
            }
            Self::Missing(server) => write!(
                f,
                "{} is not installed. Install it on the controller host: {}",
                server.command, server.install_hint
            ),
            Self::CommandPermissionDenied(command) => write!(
                f,
                "the controller does not have permission to access {command}"
            ),
            Self::CommandNotExecutable(command) => {
                write!(f, "{command} is not executable by the controller")
            }
            Self::Spawn(msg) => write!(f, "could not start the language server: {msg}"),
            Self::Protocol(msg) => write!(f, "language server protocol error: {msg}"),
            Self::Timeout(what) => write!(f, "{what} did not arrive in time"),
            Self::NoDirectory => write!(f, "the project has no enrolled directory"),
        }
    }
}
impl std::error::Error for LspError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticRow {
    pub path: String,
    pub line: u32,
    pub column: u32,
    pub severity: String,
    pub message: String,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticReport {
    pub language: String,
    pub server: String,
    pub path: String,
    pub status: String,
    pub diagnostics: Vec<DiagnosticRow>,
    pub error: Option<String>,
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unconfined: Option<String>,
}

fn language_of(path: &Path) -> &'static str {
    match path.extension().and_then(|value| value.to_str()) {
        Some("rs") => "rust",
        Some("ts") | Some("tsx") | Some("mts") | Some("cts") => "typescript",
        Some("js") | Some("jsx") | Some("mjs") | Some("cjs") => "javascript",
        Some("py") => "python",
        Some("go") => "go",
        Some("c") | Some("h") => "c",
        Some("cc") | Some("cpp") | Some("hpp") | Some("cxx") => "cpp",
        Some("sh") | Some("bash") => "shell",
        Some("lua") => "lua",
        Some("html") => "html",
        Some("css") | Some("scss") => "css",
        Some("json") => "json",
        Some("yaml") | Some("yml") => "yaml",
        _ => "unknown",
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DidOpenTextDocumentParams<'a> {
    text_document: TextDocumentItem<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TextDocumentItem<'a> {
    uri: &'a str,
    language_id: &'a str,
    version: i32,
    text: &'a str,
}

fn severity_name(severity: Option<i64>) -> &'static str {
    match severity {
        Some(1) => "error",
        Some(2) => "warning",
        Some(3) => "info",
        Some(4) => "hint",
        _ => "unspecified",
    }
}

fn framed_send(stdin: &Mutex<ChildStdin>, value: &Value) -> Result<(), LspError> {
    let body = serde_json::to_string(value).map_err(|e| LspError::Protocol(e.to_string()))?;
    let mut stdin = stdin
        .lock()
        .map_err(|_| LspError::Protocol("the server input lock is poisoned".to_string()))?;
    write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len())
        .and_then(|_| stdin.flush())
        .map_err(|e| LspError::Protocol(format!("server closed its input: {e}")))
}

/// What the reader thread has learned from one server: the latest published
/// diagnostics per URI, and the state of the server's background check
/// (rust-analyzer's flycheck). The wait in `diagnose_with_server` trusts
/// `flycheck_complete` before calling an empty publication a result, and only
/// for a server that actually emits flycheck progress.
#[derive(Debug, Default)]
struct AnalysisState {
    inner: Mutex<AnalysisInner>,
}

#[derive(Debug, Default)]
struct AnalysisInner {
    diagnostics: HashMap<String, Vec<DiagnosticRow>>,
    /// Flycheck progress tokens that have begun and not yet ended. Each check
    /// is tracked under its own token, so one check ending cannot mark an
    /// overlapping check complete.
    flycheck_active: HashSet<String>,
    /// Set when any flycheck check has ended since the document was last
    /// changed. An empty publication is a result only while this is set and no
    /// check is still running.
    flycheck_completed: bool,
}

impl AnalysisState {
    fn record(&self, uri: &str, rows: Vec<DiagnosticRow>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.diagnostics.insert(uri.to_string(), rows);
        }
    }

    /// A background check started under its own progress token.
    fn flycheck_begin(&self, token: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.flycheck_active.insert(token.to_string());
        }
    }

    /// One check finished: retire its token. A completion only counts once no
    /// other check is still running, so overlapping checks cannot cross-complete.
    fn flycheck_end(&self, token: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.flycheck_active.remove(token);
            guard.flycheck_completed = true;
        }
    }

    /// Drop everything remembered about one URI: its diagnostics and any flycheck
    /// completion. Called on didChange so a prior version's rows never satisfy a
    /// wait and a stale completion never vouches for a new version.
    fn forget(&self, uri: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.diagnostics.remove(uri);
            guard.flycheck_completed = false;
        }
    }

    /// The latest publication for one URI, if the server ever published one.
    fn snapshot(&self, uri: &str) -> Option<Vec<DiagnosticRow>> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.diagnostics.get(uri).cloned())
    }

    /// True when a background check has completed and none is still running:
    /// the state in which an empty publication is a trustworthy result.
    fn flycheck_complete(&self) -> bool {
        self.inner
            .lock()
            .map(|guard| guard.flycheck_completed && guard.flycheck_active.is_empty())
            .unwrap_or(false)
    }
}

struct ServerProcess {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    reader: Receiver<Value>,
    unconfined: Option<String>,
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = framed_send(
            &self.stdin,
            &json!({"jsonrpc": "2.0", "id": 999_999, "method": "shutdown", "params": null}),
        );
        let _ = framed_send(&self.stdin, &json!({"jsonrpc": "2.0", "method": "exit"}));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl ServerProcess {
    fn spawn(
        executable: &Path,
        args: &[String],
        root: &Path,
        sandbox: &crate::sandbox::Sandbox,
    ) -> Result<(Self, Arc<AnalysisState>), LspError> {
        let (mut child, unconfined) = sandbox
            .spawn(root, &executable.to_string_lossy(), args, &[])
            .map_err(LspError::Spawn)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LspError::Spawn("the server closed stdin before startup".to_string()))?;
        let stdout = child.stdout.take().ok_or_else(|| {
            LspError::Spawn("the server closed stdout before startup".to_string())
        })?;
        let (tx, rx) = mpsc::channel();
        let state: Arc<AnalysisState> = Arc::new(AnalysisState::default());
        let stdin = Arc::new(Mutex::new(stdin));
        let reader_stdin = Arc::clone(&stdin);
        let reader_state = Arc::clone(&state);
        std::thread::spawn(move || reader_loop(stdout, tx, reader_stdin, reader_state));
        Ok((
            Self {
                child,
                stdin,
                reader: rx,
                unconfined,
            },
            state,
        ))
    }

    fn rpc(
        &self,
        next_id: &AtomicU64,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, LspError> {
        let id = next_id.fetch_add(1, Ordering::SeqCst) + 1;
        framed_send(
            &self.stdin,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(LspError::Timeout(method.to_string()));
            }
            match self.reader.recv_timeout(remaining) {
                Ok(message) => {
                    if message.get("id") == Some(&json!(id)) {
                        if let Some(error) = message.get("error") {
                            return Err(LspError::Protocol(format!(
                                "{method} failed: {}",
                                error["message"].as_str().unwrap_or("unknown")
                            )));
                        }
                        return Ok(message["result"].clone());
                    }
                    // Responses to earlier requests stay with the reader's queue.
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(LspError::Timeout(method.to_string()));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(LspError::Protocol(
                        "the language server stopped responding".to_string(),
                    ));
                }
            }
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), LspError> {
        framed_send(
            &self.stdin,
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
        )
    }

    /// True while the server process has not exited. An unchanged-file retry
    /// uses this to notice a server that died since the last call instead of
    /// waiting on a process that will never publish again.
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

/// Parse framed messages off the wire. Publications land in the shared state,
/// flycheck progress updates the completion flag, server->client requests are
/// answered immediately so a server never stalls waiting for this minimal
/// client, and only responses to our own requests travel the channel.
fn reader_loop(
    stdout: std::process::ChildStdout,
    responses: mpsc::Sender<Value>,
    stdin: Arc<Mutex<ChildStdin>>,
    state: Arc<AnalysisState>,
) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut content_length: Option<usize> = None;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => return,
                Ok(_) => {
                    let trimmed = line.trim_end();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some(rest) = trimmed.strip_prefix("Content-Length:").map(str::trim) {
                        content_length = rest.parse().ok();
                    }
                }
                Err(_) => return,
            }
        }
        let Some(length) = content_length else {
            return;
        };
        if length > FRAME_CAP {
            return;
        }
        let mut body = vec![0u8; length];
        if std::io::Read::read_exact(&mut reader, &mut body).is_err() {
            return;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        if message["method"] == "textDocument/publishDiagnostics" {
            let uri = message["params"]["uri"].as_str().unwrap_or("");
            let path = Url::parse(uri)
                .ok()
                .filter(|url| url.scheme() == "file")
                .and_then(|url| url.to_file_path().ok())
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| uri.strip_prefix("file://").unwrap_or(uri).to_string());
            let rows: Vec<DiagnosticRow> = message["params"]["diagnostics"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|diagnostic| {
                    let start = &diagnostic["range"]["start"];
                    DiagnosticRow {
                        path: path.clone(),
                        line: start["line"].as_u64().unwrap_or(0) as u32,
                        column: start["character"].as_u64().unwrap_or(0) as u32,
                        severity: severity_name(diagnostic["severity"].as_i64()).to_string(),
                        message: diagnostic["message"].as_str().unwrap_or("").to_string(),
                        source: diagnostic["source"].as_str().map(str::to_string),
                    }
                })
                .collect();
            state.record(uri, rows);
            continue;
        }
        if message["method"] == "$/progress" {
            // rust-analyzer reports its background check as progress under
            // its flycheck token prefix. Each check is tracked by its own
            // token; only when every outstanding check has ended does an
            // empty publication become a result.
            let token = message["params"]["token"].as_str().unwrap_or("");
            if token.starts_with(FLYCHECK_PROGRESS_PREFIX) {
                match message["params"]["value"]["kind"].as_str() {
                    Some("begin") => state.flycheck_begin(token),
                    Some("end") => state.flycheck_end(token),
                    _ => {}
                }
            }
            continue;
        }
        if message.get("id").is_some() && message.get("method").is_some() {
            // Server->client request (window/workDoneProgress/create,
            // client/registerCapability, workspace/diagnostic/refresh, ...):
            // acknowledge with an empty result so the server keeps moving.
            let id = message["id"].clone();
            let _ = framed_send(&stdin, &json!({"jsonrpc": "2.0", "id": id, "result": null}));
            continue;
        }
        if message.get("id").is_some() {
            // A response to one of our requests.
            if responses.send(message).is_err() {
                return;
            }
        }
        // Anything else (plain notifications we do not model) is dropped.
    }
}

fn file_url(path: &Path) -> Result<Url, LspError> {
    let error = || LspError::Protocol(format!("cannot make a file URI for {}", path.display()));
    let absolute = std::path::absolute(path).map_err(|_| error())?;
    Url::from_file_path(absolute).map_err(|()| error())
}

/// Diagnose one file with the language server for its language. One server
/// process is kept alive per (workspace, language) so a slow first analysis
/// progresses across calls instead of restarting from zero; the wait for a
/// publication is bounded and honest about unfinished analysis.
pub fn diagnose(
    settings: &LspSettings,
    root: &Path,
    relative_path: &str,
    text: Option<&str>,
) -> Result<DiagnosticReport, LspError> {
    diagnose_in(
        settings,
        root,
        relative_path,
        text,
        &crate::sandbox::Sandbox::default(),
    )
}

/// Per-call wait for diagnostics, configurable for slow hosts. An invalid or
/// missing value falls back to the default; the wait stays honest either way.
fn diagnostic_wait() -> Duration {
    std::env::var("ENTROPY_LSP_DIAGNOSTIC_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(DIAGNOSTIC_WAIT)
}

fn now_ms() -> u64 {
    UNIX_EPOCH
        .elapsed()
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// A live server process kept for one (workspace, language) pair under one
/// spawn policy. `policy` fingerprints the sandbox policy and the resolved
/// executable the process was spawned with; a call whose fingerprint differs
/// must never reuse it, so a stricter sandbox or a changed executable always
/// gets a freshly admitted process instead of a looser cached one.
struct CachedServer {
    policy: String,
    process: Mutex<ServerProcess>,
    next_id: AtomicU64,
    state: Arc<AnalysisState>,
    /// uri -> (text last synced to the server, next version to use)
    synced: Mutex<HashMap<String, (String, i32)>>,
    /// Millis since the UNIX epoch of the last call that used this server.
    last_used: AtomicU64,
}

type ServerKey = (PathBuf, String);
type ServerCache = Arc<Mutex<HashMap<ServerKey, Arc<CachedServer>>>>;

/// Fingerprint of everything `Sandbox::spawn` admission and confinement read:
/// the sandbox policy, the network flags that tighten it, the state directory
/// it mounts from, the read-only flag, whether a Docker runtime is in play,
/// the agent identity that keys managed rules, and the resolved executable.
/// Two calls may share a cached server only when their fingerprints match.
fn spawn_fingerprint(sandbox: &crate::sandbox::Sandbox, executable: &Path) -> String {
    let state_dir = match sandbox.state_dir.as_deref() {
        Some(path) => json!(path.to_string_lossy().into_owned()),
        None => Value::Null,
    };
    let agent = match sandbox.agent.as_deref() {
        Some(name) => json!(name),
        None => Value::Null,
    };
    json!({
        "policy": serde_json::to_value(&sandbox.settings.sandbox).unwrap_or(Value::Null),
        "offline": sandbox.settings.offline,
        "local_only": sandbox.settings.local_only,
        "plan_mode": sandbox.settings.plan_mode,
        "state_dir": state_dir,
        "read_only": sandbox.read_only,
        "docker": sandbox.environment.is_some(),
        "agent": agent,
        "executable": json!(executable.to_string_lossy().into_owned()),
    })
    .to_string()
}

/// The process cache, created on first use. A lazy reaper shuts down servers
/// that idle out; entries still in use are only dropped once their last call
/// returns, because `ServerProcess::drop` is what kills the child.
fn server_cache() -> ServerCache {
    static CACHE: OnceLock<ServerCache> = OnceLock::new();
    Arc::clone(CACHE.get_or_init(|| {
        let cache: ServerCache = Arc::new(Mutex::new(HashMap::new()));
        let reaper = Arc::clone(&cache);
        std::thread::spawn(move || loop {
            std::thread::sleep(REAPER_INTERVAL);
            let cutoff = now_ms().saturating_sub(SERVER_IDLE_TTL.as_millis() as u64);
            reaper
                .lock()
                .unwrap()
                .retain(|_, server| server.last_used.load(Ordering::SeqCst) >= cutoff);
        });
        cache
    }))
}

/// Hand out the cached server for a key, or start a fresh one. The bool says
/// whether this call got a brand-new process (and must initialize it). A fresh
/// process is deliberately NOT cached here: the caller caches it only after
/// initialize succeeds, so a server that fails to initialize is dropped (and
/// killed) instead of lingering half-built for the next call to reuse.
fn acquire_server(
    key: ServerKey,
    executable: &Path,
    args: &[String],
    root: &Path,
    sandbox: &crate::sandbox::Sandbox,
) -> Result<(Arc<CachedServer>, bool), LspError> {
    let cache = server_cache();
    let fingerprint = spawn_fingerprint(sandbox, executable);
    {
        let mut map = cache.lock().unwrap();
        if let Some(server) = map.get(&key).cloned() {
            let idle = now_ms().saturating_sub(server.last_used.load(Ordering::SeqCst));
            // Reuse only a server spawned under the same sandbox policy and
            // executable. A stricter policy or a changed executable must not
            // inherit a looser process: evict the mismatched entry and fall
            // through to a fresh, freshly-admitted spawn.
            if server.policy == fingerprint && idle < SERVER_IDLE_TTL.as_millis() as u64 {
                server.last_used.store(now_ms(), Ordering::SeqCst);
                return Ok((server, false));
            }
            map.remove(&key);
        }
    }
    let (process, state) = ServerProcess::spawn(executable, args, root, sandbox)?;
    let server = Arc::new(CachedServer {
        policy: fingerprint,
        process: Mutex::new(process),
        next_id: AtomicU64::new(0),
        state,
        synced: Mutex::new(HashMap::new()),
        last_used: AtomicU64::new(now_ms()),
    });
    Ok((server, true))
}

/// Record a freshly initialized server in the cache, keeping the size cap. The
/// entry just added was touched last, so it is the last to be evicted.
fn remember_server(key: ServerKey, server: &Arc<CachedServer>) {
    let cache = server_cache();
    let mut map = cache.lock().unwrap();
    map.insert(key, Arc::clone(server));
    if map.len() > MAX_CACHED_SERVERS {
        let mut order: Vec<(u64, ServerKey)> = map
            .iter()
            .map(|(key, server)| (server.last_used.load(Ordering::SeqCst), key.clone()))
            .collect();
        order.sort();
        for (_, key) in order.iter().take(map.len() - MAX_CACHED_SERVERS) {
            map.remove(key);
        }
    }
}

/// Errors that mean a cached server is gone; the caller must retry it fresh.
fn indicates_dead_server(error: &LspError) -> bool {
    match error {
        LspError::Protocol(message) => {
            message == "the language server stopped responding"
                || message.starts_with("server closed its input")
        }
        _ => false,
    }
}

pub(crate) fn diagnose_in(
    settings: &LspSettings,
    root: &Path,
    relative_path: &str,
    text: Option<&str>,
    sandbox: &crate::sandbox::Sandbox,
) -> Result<DiagnosticReport, LspError> {
    let clean = relative_path.trim_start_matches('/');
    if clean.contains("..") {
        return Err(LspError::Protocol(format!(
            "path '{relative_path}' escapes the workspace"
        )));
    }
    let absolute = root.join(clean);
    if !absolute.is_file() {
        return Err(LspError::Protocol(format!(
            "no such file in the workspace: {relative_path}"
        )));
    }
    if let (Ok(root), Ok(file)) = (root.canonicalize(), absolute.canonicalize()) {
        if !file.starts_with(root) {
            return Err(LspError::Protocol(format!(
                "path '{relative_path}' escapes the workspace"
            )));
        }
    }
    let language = language_of(&absolute);
    if language == "unknown" {
        return Err(LspError::Unavailable(format!(
            "no language server for {}",
            relative_path
        )));
    }
    let (server, executable) = settings.resolve_command(language)?;
    let content = match text {
        Some(text) => text.to_string(),
        None => std::fs::read_to_string(&absolute)
            .map_err(|e| LspError::Protocol(format!("read {relative_path}: {e}")))?,
    };
    let uri = file_url(&absolute)?;
    let root_uri = file_url(root)?;
    let key = (
        root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
        language.to_string(),
    );
    let mut attempt = 0;
    loop {
        attempt += 1;
        let (cached, fresh) =
            acquire_server(key.clone(), &executable, &server.args, root, sandbox)?;
        let result = diagnose_with_server(
            &cached,
            fresh,
            key.clone(),
            &server,
            root,
            root_uri.as_str(),
            relative_path,
            uri.as_str(),
            language,
            &content,
        );
        match result {
            Ok(report) => return Ok(report),
            Err(err) if !fresh && attempt == 1 && indicates_dead_server(&err) => {
                // The cached server died between calls: drop it and retry once.
                server_cache().lock().unwrap().remove(&key);
            }
            Err(err) => return Err(err),
        }
    }
}

/// One call against a cached server: initialize when fresh, sync the document
/// only when its text changed, then wait honestly for a publication that is a
/// result. A fresh server is cached only after its initialize handshake
/// succeeds, so a server that fails to initialize is never reused.
#[allow(clippy::too_many_arguments)]
fn diagnose_with_server(
    cached: &Arc<CachedServer>,
    fresh: bool,
    key: ServerKey,
    config: &LanguageServer,
    root: &Path,
    root_uri: &str,
    relative_path: &str,
    uri: &str,
    language: &str,
    content: &str,
) -> Result<DiagnosticReport, LspError> {
    let mut process = cached
        .process
        .lock()
        .map_err(|_| LspError::Protocol("the server state lock is poisoned".to_string()))?;
    if fresh {
        process
            .rpc(
                &cached.next_id,
                "initialize",
                json!({
                    "processId": null,
                    "capabilities": {
                        "textDocument": {"synchronization": {"didSave": false}},
                        // Declaring this lets rust-analyzer report its
                        // background check, which is how an empty
                        // publication becomes distinguishable from unfinished
                        // analysis.
                        "window": {"workDoneProgress": true},
                    },
                    "workspaceFolders": [{
                        "uri": root_uri,
                        "name": root.file_name().and_then(|name| name.to_str()).unwrap_or("workspace"),
                    }],
                    "rootUri": root_uri,
                }),
                INIT_TIMEOUT,
            )
            .map_err(|err| match err {
                LspError::Timeout(_) => LspError::Timeout(format!(
                    "{} did not initialize within {} seconds (check its prerequisite: {})",
                    config.command,
                    INIT_TIMEOUT.as_secs(),
                    if config.prerequisite.is_empty() {
                        "none documented"
                    } else {
                        &config.prerequisite
                    }
                )),
                other => other,
            })?;
        process.notify("initialized", json!({}))?;
        // The handshake is complete: only now is the server worth keeping. On
        // an initialize failure the caller returns early and this entry is
        // never cached, so the process is dropped (killed) instead of being
        // reused half-initialized.
        remember_server(key, cached);
    }
    // Open the document once and re-send only when its text changed: an
    // unchanged file must not re-trigger analysis on a server that is still
    // working through its first check.
    {
        let mut synced = cached
            .synced
            .lock()
            .map_err(|_| LspError::Protocol("the sync state lock is poisoned".to_string()))?;
        match synced.get(uri) {
            None => {
                process.notify(
                    "textDocument/didOpen",
                    json!(DidOpenTextDocumentParams {
                        text_document: TextDocumentItem {
                            uri,
                            language_id: language,
                            version: 1,
                            text: content,
                        },
                    }),
                )?;
                synced.insert(uri.to_string(), (content.to_string(), 2));
            }
            Some((last, _version)) if last == content => {
                // Nothing to sync, but the cached server may have died since
                // the last call. Confirm it is still alive; a dead server must
                // reach the caller's evict-and-retry-fresh branch instead of
                // leaving this call waiting on a process that will never
                // publish again.
                if !process.alive() {
                    return Err(LspError::Protocol(
                        "the language server stopped responding".to_string(),
                    ));
                }
            }
            Some((_, version)) => {
                let next = *version;
                process.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": {"uri": uri, "version": next},
                        "contentChanges": [{"text": content}],
                    }),
                )?;
                // A changed file invalidates the previous version's state:
                // drop its diagnostics so stale rows never satisfy the wait,
                // and reset flycheck completion so only a check that ends
                // after this change vouches for the new version.
                cached.state.forget(uri);
                synced.insert(uri.to_string(), (content.to_string(), next + 1));
            }
        }
    }
    // Servers often publish an empty set before their analysis finishes. For
    // rust-analyzer an empty publication is a result only once its background
    // check has completed; before that the honest answer is "still indexing".
    // Other language servers emit no flycheck completion signal at all, so
    // for them a publication -- empty or not -- is the result.
    let awaits_flycheck = language == "rust";
    let budget = diagnostic_wait();
    let deadline = Instant::now() + budget;
    let (received, mut rows) = loop {
        if let Some(published) = cached.state.snapshot(uri) {
            let is_result =
                !published.is_empty() || !awaits_flycheck || cached.state.flycheck_complete();
            if is_result {
                break (true, published);
            }
        }
        if Instant::now() >= deadline {
            break (false, Vec::new());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let unconfined = process.unconfined.clone();
    drop(process);
    rows.truncate(MAX_DIAGNOSTICS);
    let status = if received { "ok" } else { "pending" };
    let hint = (!received).then(|| {
        format!(
            "still indexing: the server had not finished analysing this file within {} seconds; retry shortly, an empty result is not yet known{}",
            budget.as_secs(),
            if config.prerequisite.is_empty() {
                String::new()
            } else {
                format!(" (it needs {})", config.prerequisite)
            }
        )
    });
    Ok(DiagnosticReport {
        language: language.to_string(),
        server: config.command.clone(),
        path: relative_path.to_string(),
        status: status.to_string(),
        diagnostics: rows,
        error: None,
        hint,
        unconfined,
    })
}

/// Which servers are installed right now, for the settings page.
pub fn installed_status(settings: &LspSettings) -> Vec<Value> {
    let overrides = settings.overrides().unwrap_or_default();
    registry()
        .iter()
        .map(|server| {
            let over = overrides
                .iter()
                .find(|value| value.language == server.language)
                .cloned();
            let disabled = over.as_ref().is_some_and(|value| !value.enabled);
            let (state, resolved, hint, lookup_issue) = if disabled {
                ("disabled", String::new(), None, None)
            } else {
                match settings.resolve_command(&server.language) {
                    Ok((_, path)) => ("installed", path.display().to_string(), None, None),
                    Err(LspError::CommandPermissionDenied(_)) => {
                        ("missing", String::new(), None, Some("permission_denied"))
                    }
                    Err(LspError::CommandNotExecutable(_)) => {
                        ("missing", String::new(), None, Some("not_executable"))
                    }
                    Err(_) => ("missing", String::new(), Some(&server.install_hint), None),
                }
            };
            let mut status = json!({
                "language": server.language,
                "command": server.command,
                "state": state,
                "installed": state == "installed",
                "resolved_path": resolved,
                "install_hint": hint,
                "prerequisite": server.prerequisite,
            });
            if let Some(issue) = lookup_issue {
                status["lookup_issue"] = json!(issue);
            }
            status
        })
        .collect()
}

/// Render a diagnostic report for a tool result: bounded, severity-tagged,
/// with honest status when nothing arrived.
pub fn render_report(report: &DiagnosticReport) -> String {
    let mut out = format!(
        "diagnostics for {} via {}: status: {}",
        report.path, report.server, report.status
    );
    if let Some(error) = &report.error {
        out.push_str(&format!("\nerror: {error}"));
    }
    if let Some(hint) = &report.hint {
        out.push_str(&format!("\n{hint}"));
    }
    if report.diagnostics.is_empty() && report.status == "ok" {
        out.push_str("\nno diagnostics reported");
        return out;
    }
    for row in &report.diagnostics {
        out.push_str(&format!(
            "\n{}:{}:{} [{}] {}{}",
            row.line,
            row.column,
            row.severity,
            row.source.as_deref().unwrap_or("server"),
            row.message,
            ""
        ));
    }
    if report.diagnostics.len() >= MAX_DIAGNOSTICS {
        out.push_str(&format!(
            "\n[stopped at {MAX_DIAGNOSTICS} diagnostics; fix the first ones and re-run]"
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::spawn_fingerprint;
    use crate::sandbox::{Sandbox, WorkspaceMode};
    use std::path::Path;

    /// P1a: the cache identity must track the sandbox policy and the resolved
    /// executable, so a stricter policy or a changed binary never reuses a
    /// server spawned under a looser one. (The behavioural half -- a changed
    /// executable respawning instead of being reused -- is covered by
    /// `a_changed_executable_is_not_served_by_the_cached_server` in
    /// m38_lsp_wire; sandbox enforcement varies by host, so the policy half is
    /// checked here at the cache-key level.)
    #[test]
    fn cache_identity_tracks_sandbox_policy_and_executable() {
        let exe = Path::new("/usr/bin/rust-analyzer");
        let base = Sandbox::default();
        let base_fp = spawn_fingerprint(&base, exe);
        // An identical policy and executable reuse the same cache identity.
        assert_eq!(base_fp, spawn_fingerprint(&Sandbox::default(), exe));

        // A workspace policy stricter than the trusted-local default must not
        // inherit a server spawned without it.
        let mut folder = Sandbox::default();
        folder.settings.sandbox.workspace = WorkspaceMode::Folder;
        assert_ne!(base_fp, spawn_fingerprint(&folder, exe));
        let mut managed = Sandbox::default();
        managed.settings.sandbox.workspace = WorkspaceMode::Managed;
        assert_ne!(base_fp, spawn_fingerprint(&managed, exe));

        // A read-only run is a different confinement than a writable one.
        let mut read_only = Sandbox::default();
        read_only.read_only = true;
        assert_ne!(base_fp, spawn_fingerprint(&read_only, exe));

        // A changed resolved executable is a different cache identity.
        assert_ne!(
            base_fp,
            spawn_fingerprint(&base, Path::new("/opt/rust-analyzer"))
        );
    }
}
