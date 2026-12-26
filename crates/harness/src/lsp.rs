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
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
// The worker child is a std process on Unix and a confined-process shim on
// Windows; both expose the same fields and methods the transport needs.
#[cfg(windows)]
use crate::windows_isolation::{
    ConfinedChild as Child, ConfinedChildStdin as ChildStdin, ConfinedChildStdout as ChildStdout,
};
#[cfg(not(windows))]
use std::process::{Child, ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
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
    /// The latest document version the client sent for each URI. A publication
    /// whose `version` is present and lower than the expected one is a late
    /// answer for an older version: it must never satisfy a wait for the new
    /// version.
    expected_versions: HashMap<String, i32>,
    /// Flycheck progress tokens that have begun and not yet ended, with the
    /// generation each began in. A check that began before a document edit
    /// analysed the old state and cannot vouch for the edited version.
    flycheck_active: HashMap<String, u64>,
    /// The document generation: incremented on every document change
    /// (didChange). Only a check that began at or after the current
    /// generation counts toward completion.
    generation: u64,
    /// The latest generation a completed check began in, once any check has
    /// completed.
    completed_generation: Option<u64>,
}

impl AnalysisState {
    fn record(&self, uri: &str, rows: Vec<DiagnosticRow>, version: Option<i64>) {
        if let Ok(mut guard) = self.inner.lock() {
            if let (Some(version), Some(expected)) = (version, guard.expected_versions.get(uri)) {
                if (version as i32) < *expected {
                    // A late publication for an older version: the document
                    // has moved on, so these rows must not be recorded.
                    return;
                }
            }
            guard.diagnostics.insert(uri.to_string(), rows);
        }
    }

    /// A background check started under its own progress token. It records
    /// the generation it began in: a check begun before a document edit can
    /// only ever vouch for the pre-edit state.
    fn flycheck_begin(&self, token: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            let generation = guard.generation;
            guard.flycheck_active.insert(token.to_string(), generation);
        }
    }

    /// One check finished: retire its token. An end for an unknown token is
    /// ignored. A completion only counts when the check began at or after the
    /// current generation and no check is still running, so a pre-edit check
    /// ending after an edit cannot certify the edited version and overlapping
    /// checks cannot cross-complete.
    fn flycheck_end(&self, token: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(began_in) = guard.flycheck_active.remove(token) {
                guard.completed_generation = Some(
                    guard
                        .completed_generation
                        .map_or(began_in, |old| old.max(began_in)),
                );
            }
        }
    }

    /// The client sent a version of one document (didOpen or didChange):
    /// record the version it carries, so a late publication for an older
    /// version is dropped instead of satisfying a wait for the new one.
    /// `clear` also drops diagnostics already published for the URI: every
    /// sync asks for a fresh analysis, and a publication from before the
    /// sync was analysed against content that may have changed since. Called
    /// BEFORE the sync goes on the wire, so a publication the reader records
    /// after this point always belongs to the new version.
    fn begin_sync(&self, uri: &str, version: i32, clear: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            if clear {
                guard.diagnostics.remove(uri);
            }
            guard.expected_versions.insert(uri.to_string(), version);
        }
    }

    /// The client changed a document (didChange), or opened it with text
    /// that differs from the disk: the same invalidation as an edit --
    /// earlier rows for the URI are dropped -- and the document generation
    /// moves on, so a check that began before the change analysed the old
    /// state and can never vouch for the new version. Only edits move the
    /// generation: for a file that matches the disk, the server's
    /// workspace-load check is the only analysis that ever runs, and its
    /// result must still count (with the generation bumped on such an open
    /// as well, rust-analyzer 1.99.1 left clean files "still indexing"
    /// forever, because its workspace check began before the didOpen).
    fn begin_edit(&self, uri: &str, version: i32) {
        self.begin_sync(uri, version, true);
        if let Ok(mut guard) = self.inner.lock() {
            guard.generation += 1;
        }
    }

    /// The latest publication for one URI, if the server ever published one.
    fn snapshot(&self, uri: &str) -> Option<Vec<DiagnosticRow>> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.diagnostics.get(uri).cloned())
    }

    /// True when a background check that began at or after the current
    /// generation has completed and none is still running: the state in which
    /// an empty publication is a trustworthy result for the current version.
    /// A token left by an unmatched begin keeps this false; the bounded wait
    /// then reports an honest pending instead of a false clean.
    fn flycheck_complete(&self) -> bool {
        self.inner
            .lock()
            .map(|guard| {
                guard.flycheck_active.is_empty()
                    && guard
                        .completed_generation
                        .is_some_and(|generation| generation >= guard.generation)
            })
            .unwrap_or(false)
    }
}

struct ServerProcess {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    reader: Receiver<Value>,
    unconfined: Option<String>,
    /// An unconfined server's session. A confined server needs none:
    /// `--die-with-parent` ends everything inside with its launcher.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    session: Option<crate::resource_guard::process::Group>,
    /// Set by `force_stop`: the drop has nothing left to do.
    stopped: bool,
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        if self.stopped {
            return;
        }
        let _ = framed_send(
            &self.stdin,
            &json!({"jsonrpc": "2.0", "id": 999_999, "method": "shutdown", "params": null}),
        );
        let _ = framed_send(&self.stdin, &json!({"jsonrpc": "2.0", "method": "exit"}));
        // Before the reap below: its check processes use their own groups.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(session) = self.session.take() {
            crate::sandbox::stop_group(session, FORCED_STOP);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl ServerProcess {
    /// Kill the server and its session without writing to it. False when
    /// they are not confirmed gone by the deadline.
    fn force_stop(mut self, deadline: Instant) -> bool {
        self.stopped = true;
        #[allow(unused_mut)]
        let mut gone = true;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(session) = self.session.take() {
            let limit = deadline.saturating_duration_since(Instant::now());
            gone = crate::sandbox::stop_group(session, limit);
        }
        let _ = self.child.kill();
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return gone,
                _ if Instant::now() >= deadline => return false,
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// Spawn the server under the sandbox and return it together with the
    /// analysis state and the confinement plan the spawn actually used. The
    /// plan comes from the spawn itself (`Sandbox::spawn` records it while
    /// building the invocation), never from a re-derivation after the fact:
    /// host state can move on right after the child started, and the cache
    /// must record the plan the child really runs under.
    fn spawn(
        executable: &Path,
        args: &[String],
        root: &Path,
        sandbox: &crate::sandbox::Sandbox,
    ) -> Result<(Self, Arc<AnalysisState>, crate::sandbox::SpawnPlan), LspError> {
        let (mut child, plan) = sandbox
            .spawn(root, &executable.to_string_lossy(), args, &[])
            .map_err(LspError::Spawn)?;
        let unconfined = plan.unconfined_reason().map(str::to_string);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let session = unconfined
            .is_some()
            .then(|| crate::resource_guard::process::Group::observe(child.id()).ok())
            .flatten();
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
                #[cfg(any(target_os = "linux", target_os = "android"))]
                session,
                stopped: false,
            },
            state,
            plan,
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
    stdout: ChildStdout,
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
            // The version the publication claims. When the client already sent
            // a newer version for this URI, a lower one is a late answer for
            // the old version and is dropped instead of satisfying a wait.
            let version = message["params"]["version"].as_i64();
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
            state.record(uri, rows, version);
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
/// publication is bounded and honest about unfinished analysis. `budget` is
/// that wait: production callers take it from `diagnostic_wait`, tests pass
/// an explicit one so parallel tests never race a process-wide setting.
pub fn diagnose(
    settings: &LspSettings,
    root: &Path,
    relative_path: &str,
    text: Option<&str>,
    budget: Duration,
) -> Result<DiagnosticReport, LspError> {
    diagnose_in(
        settings,
        root,
        relative_path,
        text,
        &crate::sandbox::Sandbox::default(),
        budget,
    )
}

/// Per-call wait for diagnostics, configurable for slow hosts. An invalid or
/// missing value falls back to the default; the wait stays honest either way.
pub(crate) fn diagnostic_wait() -> Duration {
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
/// gets a freshly admitted process instead of a looser cached one. `plan`
/// records the confinement the process actually got: `Sandbox::spawn` returns
/// the plan it used to build the child, so it cannot drift from what the child
/// runs under, however fast host state moves afterwards (an imported SSH key,
/// a revoked eligible host root, a new specialist). Every cache hit
/// re-runs the admission decision and reuses the server only while the
/// decision still produces the same plan.
struct CachedServer {
    policy: String,
    plan: crate::sandbox::SpawnPlan,
    /// The server's `textDocumentSync.save` decision, read from its
    /// initialize result: whether it wants `textDocument/didSave` after a
    /// change, and whether that notification must carry the saved text.
    did_save: DidSave,
    process: Mutex<ServerProcess>,
    state: Arc<AnalysisState>,
    /// uri -> (text last synced to the server, next version to use)
    synced: Mutex<HashMap<String, (String, i32)>>,
    /// Millis since the UNIX epoch of the last call that used this server.
    last_used: AtomicU64,
}

/// What the server's initialize result says about `textDocument/didSave`.
/// A server that checks on save (rust-analyzer) only starts its next
/// analysis after a change when it is told the document was saved, so the
/// client sends didSave after a didChange exactly when the server asked
/// for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DidSave {
    /// The server declares no save interest: no didSave is sent.
    Off,
    /// The server wants didSave without content.
    WithoutText,
    /// The server wants didSave with the saved text.
    WithText,
}

/// Read the server's `textDocumentSync.save` declaration: absent or false
/// is no save interest; an object declares interest, and its `includeText`
/// flag asks for the saved text in the notification.
fn did_save_capability(init: &Value) -> DidSave {
    match &init["capabilities"]["textDocumentSync"]["save"] {
        Value::Bool(true) => DidSave::WithoutText,
        Value::Object(options) => {
            if options.get("includeText").and_then(Value::as_bool) == Some(true) {
                DidSave::WithText
            } else {
                DidSave::WithoutText
            }
        }
        _ => DidSave::Off,
    }
}

type ServerKey = (PathBuf, String);

/// One cache slot per (workspace, language). A slot is either a server whose
/// initialize handshake has completed, or a server that another call is
/// initializing right now. A second cold caller for the same key waits for
/// the in-flight handshake instead of launching a parallel indexer, and a
/// failed handshake is dropped from the map so nobody reuses a half-built
/// process.
struct ServerEntry {
    handshake: Mutex<Handshake>,
    completed: Condvar,
    /// When the slot was claimed, so the reaper can drop a stuck initializer.
    born: AtomicU64,
}

enum Handshake {
    Initializing,
    Ready(Arc<CachedServer>),
    /// The handshake failed and the slot is dropped; the error belongs to
    /// the caller that experienced it, waiters simply retry the spawn.
    Failed,
}

impl ServerEntry {
    fn new() -> Self {
        Self {
            handshake: Mutex::new(Handshake::Initializing),
            completed: Condvar::new(),
            born: AtomicU64::new(now_ms()),
        }
    }

    /// The handshake finished: waiters wake up and reuse the server.
    fn complete(&self, server: Arc<CachedServer>) {
        *self.handshake.lock().unwrap() = Handshake::Ready(server);
        self.completed.notify_all();
    }

    /// The handshake failed: waiters wake up and the slot is dropped, so a
    /// failed handshake is never reused.
    fn fail(&self) {
        *self.handshake.lock().unwrap() = Handshake::Failed;
        self.completed.notify_all();
    }

    /// True while the initialize handshake is still in flight.
    fn initializing(&self) -> bool {
        matches!(&*self.handshake.lock().unwrap(), Handshake::Initializing)
    }

    /// The last-used timestamp of a ready server, if the slot is ready.
    fn ready_last_used(&self) -> Option<u64> {
        match &*self.handshake.lock().unwrap() {
            Handshake::Ready(server) => Some(server.last_used.load(Ordering::SeqCst)),
            _ => None,
        }
    }
}

/// What `acquire_server` resolves for one call.
enum ServerAcquisition {
    /// A ready cached server this call's policy and the current admission
    /// decision still allow it to reuse, together with the slot the server
    /// lives in: an eviction must target the observed slot by identity, so
    /// a second observer of the same dead server can never remove the
    /// replacement a first observer already started.
    Reuse(Arc<CachedServer>, Arc<ServerEntry>),
    /// This call claimed the in-flight slot: it must spawn and initialize the
    /// server, then complete or fail the slot for anyone waiting on it.
    Spawn(Arc<ServerEntry>),
}

type ServerCache = Arc<Mutex<HashMap<ServerKey, Arc<ServerEntry>>>>;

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
        "project": sandbox.project,
        "read_only": sandbox.read_only,
        "docker": sandbox.environment.is_some(),
        "agent": agent,
        "executable": json!(executable.to_string_lossy().into_owned()),
    })
    .to_string()
}

/// The longest a settlement waits for cached servers to end.
const FORCED_STOP: Duration = Duration::from_secs(5);

/// Stop every cached server that no call is using, without the polite
/// shutdown: a server that reads nothing would block it. A cached server
/// outlives the run that started it and can write to that run's workspace.
/// False when the processes are not confirmed gone within the limit.
pub(crate) fn stop_idle_servers() -> bool {
    let deadline = Instant::now() + FORCED_STOP;
    let cache = server_cache();
    let idle: Vec<_> = loop {
        // The reaper drops servers under this lock: never wait on it unbounded.
        let mut map = match cache.try_lock() {
            Ok(map) => map,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        let keys: Vec<_> = map
            .iter()
            .filter(|(_, entry)| Arc::strong_count(entry) == 1)
            .map(|(key, _)| key.clone())
            .collect();
        break keys.iter().filter_map(|key| map.remove(key)).collect();
    };
    let mut gone = true;
    for entry in idle {
        let Some(entry) = Arc::into_inner(entry) else {
            continue;
        };
        let handshake = entry
            .handshake
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Handshake::Ready(server) = handshake else {
            continue;
        };
        let Some(server) = Arc::into_inner(server) else {
            continue;
        };
        let process = server
            .process
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        gone &= process.force_stop(deadline);
    }
    gone
}

/// The slot cache, created on first use. A lazy reaper shuts down servers
/// that idle out and drops stuck initializers; slots still in use are only
/// dropped once their last call returns, because `ServerProcess::drop` is
/// what kills the child.
fn server_cache() -> ServerCache {
    static CACHE: OnceLock<ServerCache> = OnceLock::new();
    Arc::clone(CACHE.get_or_init(|| {
        let cache: ServerCache = Arc::new(Mutex::new(HashMap::new()));
        let reaper = Arc::clone(&cache);
        std::thread::spawn(move || loop {
            std::thread::sleep(REAPER_INTERVAL);
            let now = now_ms();
            let idle_cutoff = now.saturating_sub(SERVER_IDLE_TTL.as_millis() as u64);
            // A stuck initializer is dropped once its handshake window and
            // the idle window have both passed, so a dead claim never blocks
            // the key forever. Dropping it also fails the slot and wakes
            // every caller already waiting on the handshake: they retry the
            // spawn instead of sleeping on a slot that will never complete.
            let init_cutoff =
                now.saturating_sub((INIT_TIMEOUT + SERVER_IDLE_TTL).as_millis() as u64);
            reaper.lock().unwrap().retain(|_, entry| {
                if entry.initializing() {
                    if entry.born.load(Ordering::SeqCst) >= init_cutoff {
                        return true;
                    }
                    entry.fail();
                    false
                } else {
                    Arc::strong_count(entry) > 1
                        || entry
                            .ready_last_used()
                            .is_some_and(|last| last >= idle_cutoff)
                }
            });
        });
        cache
    }))
}

/// Resolve what this call may do with the key: reuse a ready cached server,
/// or claim the in-flight slot and spawn. A ready server is reused only when
/// its spawn fingerprint still matches and the host still admits the run the
/// same way (`Sandbox::admission`); a changed or refused admission evicts
/// the slot. While another call is initializing the key, this call waits for
/// that handshake instead of launching a second indexer for the same
/// workspace; a failed handshake is never left behind for reuse.
fn acquire_server(
    key: ServerKey,
    executable: &Path,
    args: &[String],
    root: &Path,
    sandbox: &crate::sandbox::Sandbox,
) -> Result<ServerAcquisition, LspError> {
    let cache = server_cache();
    let fingerprint = spawn_fingerprint(sandbox, executable);
    let capacity_deadline = Instant::now() + INIT_TIMEOUT;
    loop {
        // Claim the key: an existing slot, or a fresh in-flight slot that
        // this call must initialize.
        let entry = {
            let mut map = cache.lock().unwrap();
            if let Some(entry) = map.get(&key).cloned() {
                entry
            } else {
                // Reserve capacity before spawning. A caller (including a
                // handshake waiter) owns an entry reference until it returns.
                // Only the map can hand out such a reference, so checking
                // its count under the map lock cannot race an acquisition.
                let retired = if map.len() >= MAX_CACHED_SERVERS {
                    let victim = map
                        .iter()
                        .filter(|(_, e)| Arc::strong_count(e) == 1)
                        .filter_map(|(k, e)| e.ready_last_used().map(|last| (last, k.clone())))
                        .min();
                    let Some((_, victim)) = victim else {
                        // Never wait while holding the map or a slot. Active
                        // calls can finish, and retries can acquire their key.
                        drop(map);
                        if Instant::now() >= capacity_deadline {
                            return Err(LspError::Timeout(
                                "all language servers are busy; retry shortly".into(),
                            ));
                        }
                        std::thread::sleep(Duration::from_millis(25));
                        continue;
                    };
                    map.remove(&victim)
                } else {
                    None
                };
                let entry = Arc::new(ServerEntry::new());
                map.insert(key.clone(), entry.clone());
                drop(map);
                drop(retired);
                return Ok(ServerAcquisition::Spawn(entry));
            }
        };
        // Wait for an in-flight handshake, then decide whether the finished
        // server may serve this call.
        {
            let mut guard = entry.handshake.lock().unwrap();
            while matches!(&*guard, Handshake::Initializing) {
                guard = entry.completed.wait(guard).unwrap();
            }
            if let Handshake::Ready(server) = &*guard {
                // Reuse only a server spawned under the same sandbox policy
                // and executable, and while the host still admits the run the
                // same way it was admitted at spawn: host state (an imported
                // SSH key, a revoked eligible host root) can change after the
                // process started. A changed or refused admission evicts the
                // slot and falls through to a fresh spawn, which applies the
                // refusal.
                let admitted = server.policy == fingerprint
                    && sandbox
                        .admission(root, &executable.to_string_lossy(), args, &[])
                        .is_ok_and(|plan| plan == server.plan);
                if admitted {
                    server.last_used.store(now_ms(), Ordering::SeqCst);
                    return Ok(ServerAcquisition::Reuse(
                        Arc::clone(server),
                        Arc::clone(&entry),
                    ));
                }
            }
        }
        // The slot is unusable -- a failed handshake, or a server this call
        // must not inherit. Drop it (only if it is still the same slot) and
        // try again: the next pass claims a fresh slot or waits on a newer
        // initializer.
        let mut map = cache.lock().unwrap();
        if map.get(&key).is_some_and(|held| Arc::ptr_eq(held, &entry)) {
            // This call and the map hold two references. An older admitted
            // call may finish, but a changed policy must neither inherit its
            // child nor displace it while it still owns the slot.
            if Arc::strong_count(&entry) > 2 {
                drop(map);
                drop(entry);
                if Instant::now() >= capacity_deadline {
                    return Err(LspError::Timeout(
                        "the language server is busy; retry shortly".into(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            map.remove(&key);
        }
    }
}

/// One deferred server fork, sent to the cache-lifetime spawner thread.
struct ServerSpawnJob {
    executable: PathBuf,
    args: Vec<String>,
    root: PathBuf,
    sandbox: crate::sandbox::Sandbox,
    reply: std::sync::mpsc::Sender<
        Result<(ServerProcess, Arc<AnalysisState>, crate::sandbox::SpawnPlan), LspError>,
    >,
}

/// The thread that forks cached servers: created on first use, never exiting
/// while the controller lives. `--die-with-parent` ties the confined server's
/// life to its forking thread (PR_SET_PDEATHSIG is thread-scoped), so a
/// server forked by a caller thread is SIGKILLed the moment that caller
/// finishes -- even while another caller still shares the cached server.
/// Forking here makes the server's life match the cache's: eviction, the idle
/// reaper and process exit end it; a finished caller no longer does.
fn server_spawner() -> std::sync::mpsc::Sender<ServerSpawnJob> {
    static SPAWNER: OnceLock<std::sync::mpsc::Sender<ServerSpawnJob>> = OnceLock::new();
    SPAWNER
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<ServerSpawnJob>();
            std::thread::spawn(move || {
                for job in rx {
                    let result =
                        ServerProcess::spawn(&job.executable, &job.args, &job.root, &job.sandbox);
                    let _ = job.reply.send(result);
                }
            });
            tx
        })
        .clone()
}

/// Fork a fresh server process on the cache-lifetime spawner thread and wait
/// for the child. The initialize handshake stays with the calling thread; only
/// the fork moves, so the server's parent thread outlives any one caller.
fn spawn_server_process(
    executable: &Path,
    args: &[String],
    root: &Path,
    sandbox: &crate::sandbox::Sandbox,
) -> Result<(ServerProcess, Arc<AnalysisState>, crate::sandbox::SpawnPlan), LspError> {
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    server_spawner()
        .send(ServerSpawnJob {
            executable: executable.to_path_buf(),
            args: args.to_vec(),
            root: root.to_path_buf(),
            sandbox: sandbox.clone(),
            reply: reply_tx,
        })
        .map_err(|_| LspError::Spawn("the server spawner is gone".to_string()))?;
    reply_rx
        .recv()
        .map_err(|_| LspError::Spawn("the server spawner died mid-spawn".to_string()))?
}

/// Spawn a fresh server for a claimed slot and complete its initialize
/// handshake. The server is visible to waiters only once the handshake
/// succeeded; on failure the caller fails the slot, so the process is dropped
/// (killed) instead of lingering half-initialized for the next call.
#[allow(clippy::too_many_arguments)]
fn spawn_and_initialize(
    entry: &Arc<ServerEntry>,
    executable: &Path,
    args: &[String],
    config: &LanguageServer,
    root: &Path,
    root_uri: &str,
    sandbox: &crate::sandbox::Sandbox,
) -> Result<Arc<CachedServer>, LspError> {
    let (process, state, plan) = spawn_server_process(executable, args, root, sandbox)?;
    // `plan` is the confinement the spawn itself used to build the child, so
    // it cannot drift from what the child runs under, however fast host state
    // moves afterwards.
    let next_id = AtomicU64::new(0);
    let initialized = process
        .rpc(
            &next_id,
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
    let did_save = did_save_capability(&initialized);
    process.notify("initialized", json!({}))?;
    let cached = Arc::new(CachedServer {
        policy: spawn_fingerprint(sandbox, executable),
        plan,
        did_save,
        process: Mutex::new(process),
        state,
        synced: Mutex::new(HashMap::new()),
        last_used: AtomicU64::new(now_ms()),
    });
    entry.complete(Arc::clone(&cached));
    Ok(cached)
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
    budget: Duration,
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
    // A caller-supplied text that differs from what is on disk makes the
    // first open an edit in everything but name: any completed workspace
    // check analysed the disk content, not the override, so it must not
    // certify it. Read the disk once here to tell the two apart; a disk
    // that cannot be read counts as different, the safe direction.
    let override_differs_from_disk = match text {
        Some(text) => std::fs::read_to_string(&absolute)
            .map(|disk| disk != text)
            .unwrap_or(true),
        None => false,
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
        match acquire_server(key.clone(), &executable, &server.args, root, sandbox)? {
            ServerAcquisition::Reuse(cached, entry) => {
                let result = diagnose_with_server(
                    &cached,
                    &server,
                    relative_path,
                    uri.as_str(),
                    language,
                    &content,
                    override_differs_from_disk,
                    budget,
                );
                match result {
                    Ok(report) => return Ok(report),
                    Err(err) if attempt == 1 && indicates_dead_server(&err) => {
                        // The cached server died between calls. Drop the slot
                        // this call observed -- by identity, never by key
                        // alone, so a replacement another observer already
                        // started is never removed -- and retry once with a
                        // fresh one.
                        let cache = server_cache();
                        let mut map = cache.lock().unwrap();
                        if map.get(&key).is_some_and(|held| Arc::ptr_eq(held, &entry)) {
                            map.remove(&key);
                        }
                    }
                    Err(err) => return Err(err),
                }
            }
            ServerAcquisition::Spawn(entry) => {
                // This call owns the fresh spawn: a refusal is applied here,
                // and a failed handshake fails the slot instead of lingering
                // half-initialized for the next call to reuse.
                match spawn_and_initialize(
                    &entry,
                    &executable,
                    &server.args,
                    &server,
                    root,
                    root_uri.as_str(),
                    sandbox,
                ) {
                    Err(err) => {
                        // Fail the observed slot so anyone waiting on the
                        // handshake wakes and retries, then drop it only
                        // while it is still the same slot.
                        entry.fail();
                        let cache = server_cache();
                        let mut map = cache.lock().unwrap();
                        if map.get(&key).is_some_and(|held| Arc::ptr_eq(held, &entry)) {
                            map.remove(&key);
                        }
                        return Err(err);
                    }
                    Ok(cached) => {
                        return Ok(diagnose_with_server(
                            &cached,
                            &server,
                            relative_path,
                            uri.as_str(),
                            language,
                            &content,
                            override_differs_from_disk,
                            budget,
                        )?);
                    }
                }
            }
        }
    }
}

/// One call against a cached server: sync the document only when its text
/// changed, then wait honestly for a publication that is a result. The
/// initialize handshake completed before the server became visible to this
/// call, so it never talks to a half-initialized process.
fn diagnose_with_server(
    cached: &Arc<CachedServer>,
    config: &LanguageServer,
    relative_path: &str,
    uri: &str,
    language: &str,
    content: &str,
    override_differs_from_disk: bool,
    budget: Duration,
) -> Result<DiagnosticReport, LspError> {
    let mut process = cached
        .process
        .lock()
        .map_err(|_| LspError::Protocol("the server state lock is poisoned".to_string()))?;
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
                // A first open carries the document's first version, and it
                // asks for a fresh analysis: nothing recorded before the open
                // may be treated as a result. The caller's text may differ
                // from the disk (an edit in everything but name), and even
                // text matching the disk may have been published for by a
                // workspace check whose content has since changed on disk.
                // Both cases drop everything published for this URI and wait
                // for the server's post-open analysis; the version is
                // recorded BEFORE the document goes on the wire, so a
                // publication the reader records afterwards always belongs
                // to this version.
                if override_differs_from_disk {
                    cached.state.begin_edit(uri, 1);
                } else {
                    // A disk-matching open is not an edit: the generation does
                    // not move, so the server's workspace check remains the
                    // analysis that can vouch for an empty publication. The
                    // completion state is deliberately NOT reset here:
                    // rust-analyzer 1.99.1 runs no flycheck for an unedited
                    // file and publishes its per-document analysis right
                    // after the open (probe: an empty set for a clean file,
                    // no flycheck token), so resetting it would leave clean
                    // files pending forever.
                    cached.state.begin_sync(uri, 1, true);
                }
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
                // Invalidate BEFORE the change goes on the wire: a late
                // publication for the old version must not satisfy this wait,
                // and the new version's own publication must never be erased
                // after it was recorded. The generation moves on too: a check
                // that began before this change cannot vouch for the new
                // version.
                cached.state.begin_edit(uri, next);
                process.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": {"uri": uri, "version": next},
                        "contentChanges": [{"text": content}],
                    }),
                )?;
                // A server that checks on save (rust-analyzer) begins its
                // next analysis of a changed document only when it is told
                // the document was saved. Without this notification the
                // generation moved by the change waits for a check that never
                // begins, and a clean edited file stays pending across every
                // retry. Send it exactly when the server's initialize result
                // asked for it, carrying the text when it asked for that too.
                // The notification is only valid while the text under
                // analysis is what is on disk: a caller-supplied override
                // that differs from disk makes the save claim false, and the
                // save-triggered check would run on the disk bytes while its
                // completion could certify the override's early empty
                // publication. Suppress it in that case; the wait stays
                // honest until an analysis of the override itself arrives.
                if !override_differs_from_disk {
                    match cached.did_save {
                        DidSave::Off => {}
                        DidSave::WithoutText => {
                            process.notify(
                                "textDocument/didSave",
                                json!({"textDocument": {"uri": uri}}),
                            )?;
                        }
                        DidSave::WithText => {
                            // The LSP specification puts the saved text at
                            // params.text, a sibling of textDocument -- not
                            // inside textDocument, where a server would not
                            // find it.
                            process.notify(
                                "textDocument/didSave",
                                json!({"textDocument": {"uri": uri}, "text": content}),
                            )?;
                        }
                    }
                }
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
    let deadline = Instant::now() + budget;
    let (received, mut rows) = loop {
        if let Some(published) = cached.state.snapshot(uri) {
            // A workspace flycheck reads disk, even if a different file
            // triggered it after this document's override was synced.
            let is_result = !published.is_empty()
                || !awaits_flycheck
                || (!override_differs_from_disk && cached.state.flycheck_complete());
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
    use super::{
        acquire_server, now_ms, spawn_fingerprint, CachedServer, DidSave, LspError,
        ServerAcquisition, ServerKey, ServerProcess,
    };
    use crate::fixture::DisposableRepo;
    use crate::sandbox::{Mode, Network, Sandbox, SpawnPlan, WorkspaceMode};
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    /// `stop_idle_servers` ends every idle server of the process, also the
    /// server of another test. Tests that call it take turns.
    #[cfg(target_os = "linux")]
    static STOP_IDLE: Mutex<()> = Mutex::new(());

    /// P1a: a cache hit must re-run the admission decision `Sandbox::spawn`
    /// would make. Importing an SSH key after an unconfined server started
    /// makes a fresh spawn refuse the run; the cached server must not be
    /// served: the slot is evicted and the fresh path applies the refusal.
    #[test]
    fn a_cache_hit_is_refused_when_host_state_no_longer_admits_the_server() {
        let repo = DisposableRepo::new("m38-lsp-p1a-admission");
        let state = repo.path("state");
        std::fs::create_dir_all(state.join("ssh-keys")).unwrap();
        let root = repo.path("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let mut sandbox = Sandbox::default();
        // Mode Off forces the unconfined path, where the SSH-key admission
        // rule applies; the workspace policy stays TrustedLocal.
        sandbox.settings.sandbox.mode = Mode::Off;
        sandbox.state_dir = Some(state.clone());
        let exe = Path::new("/bin/true");
        let key: ServerKey = (root.canonicalize().unwrap(), "rust".to_string());

        // First call: no SSH keys yet, the unconfined run is admitted; the
        // call claims the in-flight slot. Stand in for the caller's spawn
        // and record the plan the spawn actually used.
        let entry = match acquire_server(key.clone(), exe, &[], &root, &sandbox).unwrap() {
            ServerAcquisition::Spawn(entry) => entry,
            ServerAcquisition::Reuse(..) => panic!("the first call must claim a fresh slot"),
        };
        let (process, analysis, plan) = ServerProcess::spawn(exe, &[], &root, &sandbox).unwrap();
        let server = Arc::new(CachedServer {
            policy: spawn_fingerprint(&sandbox, exe),
            plan,
            did_save: DidSave::Off,
            process: Mutex::new(process),
            state: analysis,
            synced: Mutex::new(HashMap::new()),
            last_used: AtomicU64::new(now_ms()),
        });
        entry.complete(Arc::clone(&server));
        drop(entry);

        // An unchanged host state reuses the cached server.
        match acquire_server(key.clone(), exe, &[], &root, &sandbox).unwrap() {
            ServerAcquisition::Reuse(again, ..) => assert!(Arc::ptr_eq(&server, &again)),
            ServerAcquisition::Spawn(_) => {
                panic!("an unchanged admission must reuse the server")
            }
        }

        // The controller imports an SSH key: a fresh spawn would now refuse
        // the unconfined run. The cache hit must not serve the old process:
        // the slot is evicted and the fresh path applies the refusal.
        std::fs::write(state.join("ssh-keys/imported"), "key").unwrap();
        match acquire_server(key.clone(), exe, &[], &root, &sandbox).unwrap() {
            ServerAcquisition::Reuse(..) => {
                panic!("a changed admission must evict the cached server, not reuse it")
            }
            ServerAcquisition::Spawn(_) => {
                let refused = ServerProcess::spawn(exe, &[], &root, &sandbox);
                assert!(
                    matches!(refused, Err(LspError::Spawn(_))),
                    "a fresh spawn under the new host state must be refused"
                );
            }
        }
    }

    /// P1 (round 4): the confined plan carries the effective confinement, so
    /// a host-state change that would make a fresh spawn confine differently
    /// is a different plan. Profile state appearing after a confined
    /// host-network spawn drops host networking (sandbox.rs command build);
    /// the cached server must be evicted instead of reused under a
    /// confinement it never got.
    #[test]
    fn a_cache_hit_is_refused_when_the_confinement_would_change() {
        let repo = DisposableRepo::new("m38-lsp-confined");
        let state = repo.path("state");
        std::fs::create_dir_all(&state).unwrap();
        let root = repo.path("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let mut sandbox = Sandbox::default();
        sandbox.state_dir = Some(state.clone());
        // The reviewer's scenario starts from a confined server WITH host
        // networking; the default policy isolates the network, so opt in.
        sandbox.settings.sandbox.network = Network::Host;
        let exe = Path::new("/bin/true");
        let key: ServerKey = (root.canonicalize().unwrap(), "rust".to_string());

        // The plan a fresh spawn gets right now: confined, with host network.
        let plan_now = match sandbox
            .admission(&root, &exe.to_string_lossy(), &[], &[])
            .expect("the confined fixture needs a working bwrap")
        {
            SpawnPlan::Confined(plan) => plan,
            other => panic!("the confined fixture must confine the run: {other:?}"),
        };
        assert!(plan_now.network, "host-network policy keeps host network");

        // Claim the slot and stand in for the caller's spawn, recording the
        // plan the spawn actually used exactly as production does.
        let entry = match acquire_server(key.clone(), exe, &[], &root, &sandbox).unwrap() {
            ServerAcquisition::Spawn(entry) => entry,
            ServerAcquisition::Reuse(..) => panic!("the first call must claim a fresh slot"),
        };
        let (process, analysis, plan) = ServerProcess::spawn(exe, &[], &root, &sandbox).unwrap();
        let server = Arc::new(CachedServer {
            policy: spawn_fingerprint(&sandbox, exe),
            plan,
            did_save: DidSave::Off,
            process: Mutex::new(process),
            state: analysis,
            synced: Mutex::new(HashMap::new()),
            last_used: AtomicU64::new(now_ms()),
        });
        entry.complete(Arc::clone(&server));
        drop(entry);

        // Profile state appears: a fresh spawn would now run without host
        // network. The cache hit must not serve the old child: the changed
        // confinement evicts the slot and takes the fresh path.
        std::fs::create_dir_all(state.join("profile-memory")).unwrap();
        match acquire_server(key.clone(), exe, &[], &root, &sandbox).unwrap() {
            ServerAcquisition::Reuse(..) => {
                panic!("a changed confinement must evict the cached server, not reuse it")
            }
            ServerAcquisition::Spawn(_) => {
                match sandbox
                    .admission(&root, &exe.to_string_lossy(), &[], &[])
                    .unwrap()
                {
                    SpawnPlan::Confined(plan_after) => {
                        assert!(!plan_after.network, "profile state drops host network");
                        assert_ne!(plan_now, plan_after);
                    }
                    other => panic!("the confined fixture must stay confined: {other:?}"),
                }
            }
        }
    }

    /// Round-5 P1a: the recorded plan is the confinement the spawn actually
    /// used, not a re-derived guess. Profile state appearing right after a
    /// confined host-network spawn must not relabel the child: a re-derived
    /// admission would now report isolated networking, and a future isolated
    /// admission would then match the mislabeled plan and reuse the
    /// host-network child under a confinement it never got.
    #[test]
    fn a_spawn_records_its_plan_before_host_state_can_relabel_it() {
        let repo = DisposableRepo::new("m38-lsp-p1a-window");
        let state = repo.path("state");
        std::fs::create_dir_all(&state).unwrap();
        let root = repo.path("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let mut sandbox = Sandbox::default();
        sandbox.state_dir = Some(state.clone());
        // The reviewer's scenario starts from a confined server WITH host
        // networking; the default policy isolates the network, so opt in.
        sandbox.settings.sandbox.network = Network::Host;
        let exe = Path::new("/bin/true");

        // The spawn runs now and records the confinement it used: host
        // networking.
        let (_process, _analysis, plan) = ServerProcess::spawn(exe, &[], &root, &sandbox).unwrap();
        // Host state flips in the window right after the spawn: a
        // re-derived admission would now report isolated networking for a
        // fresh run, but the child already runs with host networking. The
        // recorded plan must still say what the spawn used.
        std::fs::create_dir_all(state.join("profile-memory")).unwrap();
        match &plan {
            SpawnPlan::Confined(confined) => assert!(
                confined.network,
                "the child got host network at spawn; the recorded plan must say so"
            ),
            other => panic!("the confined fixture must confine the run: {other:?}"),
        }
    }

    /// A server can run its own check processes in their own groups. A stop
    /// of an idle server must end them too.
    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_idle_servers_ends_the_processes_they_started() {
        use std::os::unix::fs::PermissionsExt;
        let _turn = STOP_IDLE.lock().unwrap_or_else(|e| e.into_inner());
        let repo = DisposableRepo::new("lsp-stop-idle");
        let root = repo.path("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let exe = repo.path("server.sh");
        std::fs::write(
            &exe,
            "#!/bin/bash\nset -m\n(while [ -d \"$PWD\" ]; do echo x >> log; sleep 0.02; done) </dev/null >/dev/null 2>&1 &\ncat >/dev/null\nsleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut sandbox = Sandbox::default();
        sandbox.settings.sandbox.mode = Mode::Off;
        let key: ServerKey = (root.canonicalize().unwrap(), "rust".to_string());
        let ServerAcquisition::Spawn(entry) =
            acquire_server(key.clone(), &exe, &[], &root, &sandbox).unwrap()
        else {
            panic!("the first call must claim a fresh slot");
        };
        let (process, analysis, plan) = ServerProcess::spawn(&exe, &[], &root, &sandbox).unwrap();
        entry.complete(Arc::new(CachedServer {
            policy: spawn_fingerprint(&sandbox, &exe),
            plan,
            did_save: DidSave::Off,
            process: Mutex::new(process),
            state: analysis,
            synced: Mutex::new(HashMap::new()),
            last_used: AtomicU64::new(now_ms()),
        }));
        drop(entry);
        let log = root.join("log");
        let size = || std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
        let deadline = std::time::Instant::now() + TEST_WAIT;
        while size() == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the fake server wrote no log"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        super::stop_idle_servers();

        let stopped = size();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let after = size();
        // End the writer before the assertion if it survived.
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(after, stopped, "the server's process still writes");
    }

    /// An idle server that no longer reads its input must not hold up a stop.
    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_does_not_wait_for_a_server_that_reads_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let _turn = STOP_IDLE.lock().unwrap_or_else(|e| e.into_inner());
        let repo = DisposableRepo::new("lsp-stop-stuck");
        let root = repo.path("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let exe = repo.path("server.sh");
        std::fs::write(&exe, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut sandbox = Sandbox::default();
        sandbox.settings.sandbox.mode = Mode::Off;
        let key: ServerKey = (root.canonicalize().unwrap(), "rust".to_string());
        let ServerAcquisition::Spawn(entry) =
            acquire_server(key, &exe, &[], &root, &sandbox).unwrap()
        else {
            panic!("the first call must claim a fresh slot");
        };
        let (process, analysis, plan) = ServerProcess::spawn(&exe, &[], &root, &sandbox).unwrap();
        let pid = process.child.id() as libc::pid_t;
        let stdin = Arc::clone(&process.stdin);
        entry.complete(Arc::new(CachedServer {
            policy: spawn_fingerprint(&sandbox, &exe),
            plan,
            did_save: DidSave::Off,
            process: Mutex::new(process),
            state: analysis,
            synced: Mutex::new(HashMap::new()),
            last_used: AtomicU64::new(now_ms()),
        }));
        drop(entry);
        // Fill the pipe: this write holds the input lock until the server ends.
        std::thread::spawn(move || {
            let _ = super::framed_send(&stdin, &serde_json::json!("x".repeat(4 << 20)));
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        let (done, stopped) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            super::stop_idle_servers();
            let _ = done.send(());
        });
        let result = stopped.recv_timeout(TEST_WAIT);
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        result.expect("the stop must not block on the server input");
    }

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
