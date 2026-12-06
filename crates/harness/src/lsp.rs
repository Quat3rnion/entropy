//! Language Server Protocol support for agent diagnostics.
//!
//! A diagnostics-only LSP client per project directory: stdio JSON-RPC with
//! Content-Length framing, full-document sync, and a per-URI diagnostics
//! cache. The controller decides trust; a server is only started for a
//! language whose operator enabled it, and never installed implicitly.
//!
//! Honest states: `ok` (diagnostics received), `pending` (none arrived inside
//! the wait), `unavailable` (no server for this language or disabled) and
//! `failed` (server could not start or died). The tool never reports "clean"
//! just because nothing arrived.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;

const INIT_TIMEOUT: Duration = Duration::from_secs(45);
const DIAGNOSTIC_WAIT: Duration = Duration::from_secs(6);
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

fn framed_send(stdin: &mut ChildStdin, value: &Value) -> Result<(), LspError> {
    let body = serde_json::to_string(value).map_err(|e| LspError::Protocol(e.to_string()))?;
    write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len())
        .and_then(|_| stdin.flush())
        .map_err(|e| LspError::Protocol(format!("server closed its input: {e}")))
}

struct ServerProcess {
    child: Child,
    stdin: ChildStdin,
    reader: Receiver<Value>,
    next_id: u64,
    unconfined: Option<String>,
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = framed_send(
            &mut self.stdin,
            &json!({"jsonrpc": "2.0", "id": 999_999, "method": "shutdown", "params": null}),
        );
        let _ = framed_send(
            &mut self.stdin,
            &json!({"jsonrpc": "2.0", "method": "exit"}),
        );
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
    ) -> Result<(Self, Arc<Mutex<HashMap<String, Vec<DiagnosticRow>>>>), LspError> {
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
        let cache: Arc<Mutex<HashMap<String, Vec<DiagnosticRow>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let cache_sink = cache.clone();
        std::thread::spawn(move || reader_loop(stdout, tx, cache_sink));
        Ok((
            Self {
                child,
                stdin,
                reader: rx,
                next_id: 1,
                unconfined,
            },
            cache,
        ))
    }

    fn rpc(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, LspError> {
        self.next_id += 1;
        let id = self.next_id;
        framed_send(
            &mut self.stdin,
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
                    // Notifications and other responses stay with the reader.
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

    fn notify(&mut self, method: &str, params: Value) -> Result<(), LspError> {
        framed_send(
            &mut self.stdin,
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
        )
    }
}

/// Parse framed messages off the wire, collect publishDiagnostics into the
/// cache, and forward every other message to the RPC channel.
fn reader_loop(
    stdout: std::process::ChildStdout,
    tx: mpsc::Sender<Value>,
    cache: Arc<Mutex<HashMap<String, Vec<DiagnosticRow>>>>,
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
            if let Ok(mut guard) = cache.lock() {
                guard.insert(uri.to_string(), rows);
            }
            continue;
        }
        // Server->client requests must be answered or the server stalls; the
        // minimal client acknowledges capabilities requests politely.
        if message.get("id").is_some() && message.get("method").is_some() {
            if tx.send(message).is_err() {
                return;
            }
            continue;
        }
        if tx.send(message).is_err() {
            return;
        }
    }
}

fn file_url(path: &Path) -> Result<Url, LspError> {
    let error = || LspError::Protocol(format!("cannot make a file URI for {}", path.display()));
    let absolute = std::path::absolute(path).map_err(|_| error())?;
    Url::from_file_path(absolute).map_err(|()| error())
}

/// Diagnose one file: start a server for the language, open the document with
/// its current text, wait a bounded interval for publishDiagnostics, and
/// report honestly.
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
    let (mut process, cache) = ServerProcess::spawn(&executable, &server.args, root, sandbox)?;
    process
        .rpc(
            "initialize",
            json!({
                "processId": null,
                "capabilities": {
                    "textDocument": {"synchronization": {"didSave": false}},
                },
                "workspaceFolders": [{
                    "uri": root_uri.as_str(),
                    "name": root.file_name().and_then(|name| name.to_str()).unwrap_or("workspace"),
                }],
                "rootUri": root_uri.as_str(),
            }),
            INIT_TIMEOUT,
        )
        .map_err(|err| match err {
            LspError::Timeout(_) => LspError::Timeout(format!(
                "{} did not initialize within {} seconds (check its prerequisite: {})",
                server.command,
                INIT_TIMEOUT.as_secs(),
                if server.prerequisite.is_empty() {
                    "none documented"
                } else {
                    &server.prerequisite
                }
            )),
            other => other,
        })?;
    process.notify("initialized", json!({}))?;
    process.notify(
        "textDocument/didOpen",
        json!(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.as_str(),
                language_id: language,
                version: 1,
                text: &content,
            },
        }),
    )?;
    // Servers often publish an empty set first and real diagnostics after
    // analysis; keep polling until something non-empty arrives or the wait
    // expires, then report the last known set.
    let deadline = Instant::now() + DIAGNOSTIC_WAIT;
    let mut received = false;
    let mut rows = Vec::new();
    loop {
        if Instant::now() >= deadline {
            break;
        }
        if let Ok(guard) = cache.lock() {
            if let Some(cached) = guard.get(uri.as_str()) {
                received = true;
                rows = cached.clone();
                if !cached.is_empty() {
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let status = if received { "ok" } else { "pending" };
    rows.truncate(MAX_DIAGNOSTICS);
    let hint = (!received).then(|| {
        format!(
            "no diagnostics arrived within {} seconds; the server may still be indexing, or it needs {}",
            DIAGNOSTIC_WAIT.as_secs(),
            if server.prerequisite.is_empty() {
                "project context".to_string()
            } else {
                server.prerequisite.clone()
            }
        )
    });
    Ok(DiagnosticReport {
        language: language.to_string(),
        server: server.command,
        path: relative_path.to_string(),
        status: status.to_string(),
        diagnostics: rows,
        error: None,
        hint,
        unconfined: process.unconfined.clone(),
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
