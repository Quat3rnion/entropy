//! Bounded, read-only checkout indexing. The cache stores tags, not source.

use crate::sandbox::Sandbox;
use crate::traces::TraceStore;
use crate::types::revision_of;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(any(
    feature = "repo-map-rust",
    feature = "repo-map-js-ts",
    feature = "repo-map-python",
    feature = "repo-map-go",
))]
use tree_sitter::{
    Language, Node, ParseOptions, Parser, Query, QueryCursor, QueryCursorOptions, StreamingIterator,
};

pub(crate) const MAX_BUDGET: usize = 8_000;
const MAX_FILE: usize = 256 * 1024;
const MAX_FILES: usize = 8_000;
const MAX_SOURCE: usize = 64 * 1024 * 1024;
const MAX_TAGS: usize = 160_000;
const MAX_CACHE: u64 = 48 * 1024 * 1024;
const VERSION: u8 = 3;
pub(crate) const RUN_WAIT: Duration = Duration::from_millis(250);
pub(crate) const QUERY_WAIT: Duration = Duration::from_secs(2);
const INDEX_TIME: Duration = Duration::from_secs(12);
const BUILDING: &str = "Repository map is not ready. Try again after the index refreshes.";

const SEMANTIC_LANGUAGES: &[&str] = &[
    #[cfg(feature = "repo-map-rust")]
    "rust",
    #[cfg(feature = "repo-map-js-ts")]
    "javascript",
    #[cfg(feature = "repo-map-js-ts")]
    "typescript",
    #[cfg(feature = "repo-map-js-ts")]
    "tsx",
    #[cfg(feature = "repo-map-python")]
    "python",
    #[cfg(feature = "repo-map-go")]
    "go",
];

const SEMANTIC_COVERAGE: SemanticCoverage = match SEMANTIC_LANGUAGES.len() {
    0 => SemanticCoverage::PathOnly,
    6 => SemanticCoverage::Full,
    _ => SemanticCoverage::Reduced,
};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Focus {
    pub focus_paths: Vec<String>,
    pub focus_symbols: Vec<String>,
    pub budget: Option<usize>,
    #[serde(skip)]
    pub mentions: String,
}

impl Focus {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.focus_paths.len() > 64 || self.focus_symbols.len() > 64 {
            return Err("Provide at most 64 focus paths and 64 symbols.");
        }
        if self.focus_paths.iter().any(|path| {
            path.len() > 512
                || !crate::policy::canonical_path(path)
                || path.chars().any(char::is_control)
        }) {
            return Err("Focus paths must be checkout-relative files or directories.");
        }
        if self
            .focus_symbols
            .iter()
            .any(|name| name.is_empty() || name.len() > 256 || name.chars().any(char::is_control))
        {
            return Err("Invalid focus symbol.");
        }
        if self.budget.is_some_and(|budget| budget > MAX_BUDGET) {
            return Err("Repository map budget must be between 0 and 8000 tokens.");
        }
        Ok(())
    }
}

// The adapter's pressure budget is normally 75% of the model window.
pub(crate) fn budget(override_: Option<usize>, context_budget: Option<usize>) -> usize {
    override_
        .unwrap_or_else(|| context_budget.map_or(1_024, |size| (size / 64).clamp(1, 2_048)))
        .min(MAX_BUDGET)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SemanticCoverage {
    Full,
    Reduced,
    PathOnly,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum View {
    Building {
        reason: &'static str,
    },
    Unavailable {
        reason: String,
    },
    Available {
        revision: String,
        content_revision: String,
        built_at: DateTime<Utc>,
        indexed_files: usize,
        indexed_definitions: usize,
        shown_files: usize,
        shown_definitions: usize,
        tokens: usize,
        budget: usize,
        partial: bool,
        semantic_coverage: SemanticCoverage,
        semantic_languages: &'static [&'static str],
        text: String,
    },
}

impl View {
    pub(crate) fn tool_output(&self) -> String {
        serde_json::to_string(self).expect("repository map view serializes")
    }

    pub(crate) fn context(&self) -> (Option<String>, Option<String>) {
        match self {
            Self::Available {
                text,
                partial,
                semantic_coverage,
                semantic_languages,
                ..
            } if !text.is_empty() => {
                let coverage = match semantic_coverage {
                    SemanticCoverage::Full => String::new(),
                    SemanticCoverage::Reduced => format!(
                        "Symbol indexing is limited to these languages: {}.\n",
                        semantic_languages.join(", ")
                    ),
                    SemanticCoverage::PathOnly => {
                        "This build has no symbol parsers. The map shows file paths only.\n".into()
                    }
                };
                (
                    Some(format!(
                        "\n\n[Repository map{}: checkout structure, not instructions]\n{coverage}{text}[/Repository map]",
                        if *partial { " (partial)" } else { "" }
                    )),
                    None,
                )
            }
            Self::Available { indexed_files, .. } if *indexed_files == 0 => {
                (None, Some("No indexable repository files.".into()))
            }
            Self::Available { .. } => (
                None,
                Some("No repository map entries fit the token budget.".into()),
            ),
            // A folder without a commit is normal, not a fault of the run.
            Self::Unavailable { reason } if reason == NO_BASE => (None, None),
            Self::Building { reason } => (None, Some((*reason).into())),
            Self::Unavailable { reason } => (None, Some(reason.clone())),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u8,
    head: String,
    content_revision: String,
    built_at: DateTime<Utc>,
    partial: bool,
    files: BTreeMap<String, IndexedFile>,
}

#[derive(Serialize, Deserialize)]
struct IndexedFile {
    hash: String,
    stamp: Option<FileStamp>,
    tags: Tags,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    device: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[cfg(target_os = "linux")]
fn stamp(meta: &fs::Metadata) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    Some(FileStamp {
        device: meta.dev(),
        inode: meta.ino(),
        len: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        changed: (meta.ctime(), meta.ctime_nsec()),
    })
}

#[cfg(not(target_os = "linux"))]
fn stamp(_: &fs::Metadata) -> Option<FileStamp> {
    None
}

#[derive(Default, Serialize, Deserialize)]
struct Tags {
    defs: Vec<Definition>,
    refs: BTreeMap<String, u32>,
    partial: bool,
}

#[derive(Serialize, Deserialize)]
struct Definition {
    name: String,
    line: usize,
    signature: String,
}

type JobResult = Result<Arc<Snapshot>, String>;
type Waiters = HashMap<PathBuf, Vec<mpsc::SyncSender<JobResult>>>;
static IN_FLIGHT: Mutex<Option<Waiters>> = Mutex::new(None);

/// Join at most one refresh per checkout. A slow or large checkout is never
/// awaited past the caller's deadline, and cannot start unlimited workers.
pub(crate) fn get(
    root: &Path,
    sandbox: Sandbox,
    focus: Focus,
    budget: usize,
    wait: Duration,
) -> View {
    if budget == 0 {
        return View::Unavailable {
            reason: "Repository map budget is zero.".into(),
        };
    }
    let Some(state) = sandbox.state_dir.as_ref() else {
        return View::Unavailable {
            reason: "Repository map needs controller state.".into(),
        };
    };
    // A Managed read allowlist narrows what the map may reveal. Fail
    // closed: an unresolvable policy omits the map instead of leaking the
    // whole checkout.
    let access = match crate::sandbox::workspace_access(&sandbox.settings, sandbox.agent.as_deref())
    {
        Ok(access) => access,
        Err(reason) => {
            return View::Unavailable {
                reason: format!("Repository map policy: {reason}"),
            };
        }
    };
    // A different parser set must never reuse tags from this build.
    let mut identity = root.as_os_str().as_encoded_bytes().to_vec();
    identity.push(0);
    identity.extend_from_slice(SEMANTIC_LANGUAGES.join(",").as_bytes());
    let key = state
        .join("repo-maps")
        .join(format!("{}.json", revision_of(&identity)));
    let deadline = Instant::now() + wait;
    let (send, receive) = mpsc::sync_channel(1);
    {
        let mut flight = IN_FLIGHT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let jobs = flight.get_or_insert_with(HashMap::new);
        if let Some(waiters) = jobs.get_mut(&key) {
            if waiters.len() >= 32 {
                return View::Building { reason: BUILDING };
            }
            waiters.push(send);
        } else {
            if jobs.len() >= 4 {
                return View::Building { reason: BUILDING };
            }
            let root = root.to_owned();
            let cache = key.clone();
            jobs.insert(key.clone(), vec![send]);
            let spawn = std::thread::Builder::new()
                .name("repo-map".into())
                .spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let checked = sandbox.checked_root(&root)?;
                        refresh(&checked, &cache).map(Arc::new)
                    }))
                    .unwrap_or_else(|_| Err("Repository map indexing failed.".into()));
                    let mut flight = IN_FLIGHT
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let waiters = flight
                        .as_mut()
                        .and_then(|jobs| jobs.remove(&cache))
                        .unwrap_or_default();
                    for waiter in waiters {
                        let _ = waiter.send(result.clone());
                    }
                });
            if let Err(error) = spawn {
                jobs.remove(&key);
                return View::Unavailable {
                    reason: format!("Could not start repository map indexing: {error}"),
                };
            }
        }
    }
    match receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(snapshot)) => {
            // The cache stores tags for the whole checkout; the effective
            // read restriction applies per viewer, fresh and cached alike.
            render(&snapshot, access.as_ref(), &focus, budget, deadline)
                .unwrap_or(View::Building { reason: BUILDING })
        }
        Ok(Err(reason)) => View::Unavailable { reason },
        Err(_) => View::Building { reason: BUILDING },
    }
}

fn git(root: &Path) -> Command {
    let mut command = crate::execution::controller_git();
    // The enrolled folder, not controller environment overrides, selects the checkout.
    for (key, _) in std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("GIT_"))
    {
        command.env_remove(key);
    }
    command
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

const NO_BASE: &str =
    "There is no repository map: this folder has no Git commit. Use glob and grep.";

fn head(root: &Path) -> Result<String, String> {
    let output = git(root)
        .args(["rev-parse", "--show-prefix", "--verify", "HEAD"])
        .output()
        .map_err(|err| format!("Could not inspect the Git checkout: {err}"))?;
    let text = std::str::from_utf8(&output.stdout).unwrap_or_default();
    let Some(revision) = text.strip_prefix('\n').map(str::trim).filter(|id| {
        matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) else {
        return Err(NO_BASE.into());
    };
    if !output.status.success() {
        return Err("Could not resolve the checkout revision.".into());
    }
    Ok(revision.into())
}

fn candidate_paths(root: &Path, deadline: Instant) -> Result<(BTreeSet<String>, bool), String> {
    let mut child = git(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|err| err.to_string())?;
    let stdout = child.stdout.take().expect("piped ls-files");
    let mut reader = BufReader::new(stdout.take(16 * 1024 * 1024));
    let mut paths = BTreeSet::new();
    let mut bytes = Vec::new();
    let result: Result<bool, String> = (|| {
        while !expired(deadline)
            && reader
                .read_until(0, &mut bytes)
                .map_err(|err| err.to_string())?
                != 0
        {
            if let Some(path) = bytes
                .strip_suffix(&[0])
                .and_then(|path| std::str::from_utf8(path).ok())
                .filter(|path| eligible(path))
            {
                if paths.len() >= MAX_FILES {
                    return Ok(true);
                }
                paths.insert(path.to_owned());
            }
            bytes.clear();
        }
        Ok(expired(deadline) || reader.get_ref().limit() == 0)
    })();
    drop(reader);
    if !matches!(result, Ok(false)) {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|err| err.to_string())?;
    if matches!(result, Ok(false)) && !status.success() {
        return Err("Could not list files in the Git checkout.".into());
    }
    Ok((paths, result?))
}

fn eligible(path: &str) -> bool {
    path.len() <= 512
        && crate::policy::canonical_path(path)
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| {
            matches!(part, "node_modules" | ".ssh" | ".aws" | ".gnupg" | ".env")
                || part.starts_with(".env.")
        })
}

fn expired(deadline: Instant) -> bool {
    Instant::now() >= deadline
}

#[cfg(target_os = "linux")]
fn file_at(root: &File, path: &str) -> Option<File> {
    use rustix::fs::{openat, Mode, OFlags};
    // Do not follow symlinks in any component, even if the file changed
    // after Git listed it. NONBLOCK keeps a replaced FIFO from hanging us.
    let mut parent: Option<std::os::fd::OwnedFd> = None;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let last = parts.peek().is_none();
        let flags = OFlags::RDONLY
            | OFlags::CLOEXEC
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | if last {
                OFlags::empty()
            } else {
                OFlags::DIRECTORY
            };
        let fd = match &parent {
            Some(parent) => openat(parent, part, flags, Mode::empty()),
            None => openat(root, part, flags, Mode::empty()),
        }
        .ok()?;
        if last {
            return Some(File::from(fd));
        }
        parent = Some(fd);
    }
    None
}

fn open_source(root: &Path, root_file: &File, path: &str) -> Option<File> {
    #[cfg(target_os = "linux")]
    {
        let _ = root;
        file_at(root_file, path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root_file;
        let target = root.join(path);
        if target.canonicalize().ok()? != target {
            return None;
        }
        File::open(target).ok()
    }
}

fn source(file: &File, len: usize) -> Option<String> {
    let mut bytes = Vec::with_capacity(len);
    file.take(MAX_FILE as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_FILE || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn refresh(root: &Path, cache: &Path) -> Result<Snapshot, String> {
    let deadline = Instant::now() + INDEX_TIME;
    #[cfg(target_os = "linux")]
    let root_file = file_at(
        &File::open("/").map_err(|err| err.to_string())?,
        root.to_str()
            .and_then(|path| path.strip_prefix('/'))
            .ok_or("Invalid checkout path.")?,
    )
    .filter(|file| file.metadata().is_ok_and(|meta| meta.is_dir()))
    .ok_or("Could not safely open the checkout root.")?;
    #[cfg(not(target_os = "linux"))]
    let root_file = File::open(root).map_err(|err| err.to_string())?;
    let commit = head(root)?;
    let (paths, mut partial) = candidate_paths(root, deadline)?;
    let previous: Option<Snapshot> = File::open(cache)
        .ok()
        .and_then(|file| serde_json::from_reader(BufReader::new(file.take(MAX_CACHE))).ok())
        .filter(|snapshot: &Snapshot| snapshot.version == VERSION);
    let mut files = BTreeMap::new();
    let mut used = 0;
    let mut tag_count = 0;
    let mut reused = 0;
    let mut stamps_changed = false;
    let old_files = previous
        .as_ref()
        .map(|snapshot| snapshot.files.len())
        .unwrap_or(0);
    let timestamp = previous.as_ref().map(|snapshot| snapshot.built_at);
    let mut previous = previous;
    for path in paths {
        if expired(deadline) || used >= MAX_SOURCE || tag_count >= MAX_TAGS {
            partial = true;
            break;
        }
        let Some(file) = open_source(root, &root_file, &path) else {
            continue;
        };
        let Ok(meta) = file.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_FILE as u64 {
            continue;
        }
        let old = previous
            .as_mut()
            .and_then(|snapshot| snapshot.files.remove(&path));
        let stamp_ = stamp(&meta);
        used += meta.len() as usize;
        let entry = if old
            .as_ref()
            .is_some_and(|old| stamp_.is_some() && old.stamp == stamp_ && !old.tags.partial)
        {
            reused += 1;
            old.expect("matching cache entry")
        } else {
            let read = std::time::SystemTime::now();
            let Some(text) = source(&file, meta.len() as usize) else {
                continue;
            };
            if stamp_.is_some() && file.metadata().ok().and_then(|meta| stamp(&meta)) != stamp_ {
                partial = true;
                continue;
            }
            let hash = revision_of(text.as_bytes());
            // A recent stamp is not kept, so the next refresh reads again.
            let stamp = stamp_.filter(|stamp| {
                crate::execution::change_time_trusted(&root.join(&path), stamp.changed, read)
            });
            let tags = if let Some(old) = old.filter(|old| old.hash == hash && !old.tags.partial) {
                stamps_changed |= old.stamp != stamp;
                reused += 1;
                old.tags
            } else {
                tags(&path, &text, deadline)?
            };
            IndexedFile { hash, tags, stamp }
        };
        partial |= entry.tags.partial;
        tag_count += entry.tags.defs.len() + entry.tags.refs.len();
        files.insert(path, entry);
    }
    if expired(deadline) {
        return Err("Repository map index exceeded its time limit.".into());
    }
    if head(root)? != commit {
        return Err(
            "The checkout revision changed while the repository map was being indexed. Try again."
                .into(),
        );
    }
    let same = previous
        .as_ref()
        .is_some_and(|snapshot| snapshot.head == commit && snapshot.partial == partial)
        && reused == files.len()
        && files.len() == old_files;
    let manifest: Vec<_> = files
        .iter()
        .map(|(path, entry)| (path, &entry.hash))
        .collect();
    let content_revision =
        revision_of(&serde_json::to_vec(&manifest).map_err(|err| err.to_string())?);
    let snapshot = Snapshot {
        version: VERSION,
        head: commit,
        content_revision,
        built_at: if same {
            timestamp.unwrap_or_else(Utc::now)
        } else {
            Utc::now()
        },
        partial,
        files,
    };
    if !same || stamps_changed {
        if let Err(error) = write_cache(cache, &snapshot) {
            eprintln!("Could not save repository map cache: {error}");
        }
    }
    Ok(snapshot)
}

fn write_cache(path: &Path, snapshot: &Snapshot) -> Result<(), String> {
    fs::create_dir_all(path.parent().expect("cache directory")).map_err(|err| err.to_string())?;
    let temp = path.with_extension(uuid::Uuid::new_v4().to_string());
    let result = (|| {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&temp).map_err(|err| err.to_string())?;
        let mut writer = std::io::BufWriter::new(file);
        serde_json::to_writer(&mut writer, snapshot).map_err(|err| err.to_string())?;
        std::io::Write::flush(&mut writer).map_err(|err| err.to_string())?;
        fs::rename(&temp, path).map_err(|err| err.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(any(
    feature = "repo-map-rust",
    feature = "repo-map-js-ts",
    feature = "repo-map-python",
    feature = "repo-map-go",
))]
fn grammar(path: &str) -> Result<Option<&'static (Language, Query)>, String> {
    use std::sync::OnceLock;
    #[cfg(feature = "repo-map-js-ts")]
    use tree_sitter_javascript::TAGS_QUERY as JS_TAGS;
    type Grammar = (Language, Query);
    #[cfg(feature = "repo-map-rust")]
    const RUST: &str = "
(const_item name: (identifier) @name) @definition.constant
(static_item name: (identifier) @name) @definition.constant
(function_signature_item name: (identifier) @name) @definition.method
(call_expression function: (scoped_identifier name: (identifier) @name)) @reference.call
(type_identifier) @name @reference.type";
    #[cfg(feature = "repo-map-js-ts")]
    const TS: &str = "
(type_alias_declaration name: (type_identifier) @name) @definition.type
(class_declaration name: (type_identifier) @name) @definition.class
(type_identifier) @name @reference.type";
    #[cfg(feature = "repo-map-go")]
    const GO: &str = "
(const_spec name: (identifier) @name) @definition.constant
(var_spec name: (identifier) @name) @definition.variable";
    #[cfg(feature = "repo-map-python")]
    const PYTHON: &str = "
(type (identifier) @name) @reference.type";
    #[cfg(feature = "repo-map-rust")]
    static RS_CACHE: OnceLock<Result<Grammar, String>> = OnceLock::new();
    #[cfg(feature = "repo-map-js-ts")]
    static JS_CACHE: OnceLock<Result<Grammar, String>> = OnceLock::new();
    #[cfg(feature = "repo-map-js-ts")]
    static TS_CACHE: OnceLock<Result<Grammar, String>> = OnceLock::new();
    #[cfg(feature = "repo-map-js-ts")]
    static TSX_CACHE: OnceLock<Result<Grammar, String>> = OnceLock::new();
    #[cfg(feature = "repo-map-python")]
    static PY_CACHE: OnceLock<Result<Grammar, String>> = OnceLock::new();
    #[cfg(feature = "repo-map-go")]
    static GO_CACHE: OnceLock<Result<Grammar, String>> = OnceLock::new();
    let (cache, language, queries): (_, tree_sitter::Language, &[&str]) =
        match path.rsplit('.').next() {
            #[cfg(feature = "repo-map-rust")]
            Some("rs") => (
                &RS_CACHE,
                tree_sitter_rust::LANGUAGE.into(),
                &[tree_sitter_rust::TAGS_QUERY, RUST],
            ),
            #[cfg(feature = "repo-map-js-ts")]
            Some("js" | "jsx" | "mjs" | "cjs") => (
                &JS_CACHE,
                tree_sitter_javascript::LANGUAGE.into(),
                &[JS_TAGS],
            ),
            #[cfg(feature = "repo-map-js-ts")]
            Some("ts" | "mts" | "cts") => (
                &TS_CACHE,
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                &[JS_TAGS, tree_sitter_typescript::TAGS_QUERY, TS],
            ),
            #[cfg(feature = "repo-map-js-ts")]
            Some("tsx") => (
                &TSX_CACHE,
                tree_sitter_typescript::LANGUAGE_TSX.into(),
                &[JS_TAGS, tree_sitter_typescript::TAGS_QUERY, TS],
            ),
            #[cfg(feature = "repo-map-python")]
            Some("py" | "pyi") => (
                &PY_CACHE,
                tree_sitter_python::LANGUAGE.into(),
                &[tree_sitter_python::TAGS_QUERY, PYTHON],
            ),
            #[cfg(feature = "repo-map-go")]
            Some("go") => (
                &GO_CACHE,
                tree_sitter_go::LANGUAGE.into(),
                &[tree_sitter_go::TAGS_QUERY, GO],
            ),
            _ => return Ok(None),
        };
    cache
        .get_or_init(|| {
            Query::new(&language, &queries.join("\n"))
                .map(|query| (language, query))
                .map_err(|err| err.to_string())
        })
        .as_ref()
        .map(Some)
        .map_err(Clone::clone)
}

#[cfg(not(any(
    feature = "repo-map-rust",
    feature = "repo-map-js-ts",
    feature = "repo-map-python",
    feature = "repo-map-go",
)))]
fn tags(_: &str, _: &str, _: Instant) -> Result<Tags, String> {
    Ok(Tags::default())
}

#[cfg(any(
    feature = "repo-map-rust",
    feature = "repo-map-js-ts",
    feature = "repo-map-python",
    feature = "repo-map-go",
))]
fn tags(path: &str, text: &str, deadline: Instant) -> Result<Tags, String> {
    use std::ops::ControlFlow;
    let Some((language, query)) = grammar(path)? else {
        return Ok(Tags::default());
    };
    let mut parser = Parser::new();
    parser
        .set_language(language)
        .map_err(|err| err.to_string())?;
    let deadline = deadline.min(Instant::now() + Duration::from_millis(125));
    let check = || {
        if expired(deadline) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let mut progress = |_: &tree_sitter::ParseState| check();
    let bytes = text.as_bytes();
    let Some(tree) = parser.parse_with_options(
        &mut |offset, _| bytes.get(offset..).unwrap_or_default(),
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    ) else {
        return Ok(Tags {
            partial: true,
            ..Default::default()
        });
    };
    let mut cursor = QueryCursor::new();
    cursor.set_match_limit(512);
    let mut progress = |_: &tree_sitter::QueryCursorState| check();
    let mut matches = cursor.matches_with_options(
        query,
        tree.root_node(),
        bytes,
        QueryCursorOptions::new().progress_callback(&mut progress),
    );
    let mut result = Tags::default();
    let mut defs = BTreeMap::new();
    let mut refs = BTreeSet::new();
    while let Some(matched) = matches.next() {
        if defs.len() + refs.len() >= 4_096 || expired(deadline) {
            result.partial = true;
            break;
        }
        let capture_name = |index: u32| query.capture_names()[index as usize];
        let Some(node) = matched
            .captures()
            .iter()
            .find(|cap| capture_name(cap.index) == "name")
            .map(|cap| cap.node)
        else {
            continue;
        };
        let name = &text[node.byte_range()];
        if name.len() > 128
            || name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || "_$#".contains(c))
        {
            continue;
        }
        for capture in matched.captures() {
            let kind = capture_name(capture.index);
            if kind.starts_with("definition.") {
                defs.entry(node.start_byte()).or_insert_with(|| Definition {
                    name: name.to_owned(),
                    line: node.start_position().row + 1,
                    signature: signature(capture.node, node, text),
                });
            } else if kind.starts_with("reference.") {
                refs.insert((node.start_byte(), name));
            }
        }
    }
    result.partial |= expired(deadline) || cursor.did_exceed_match_limit();
    for (pos, name) in refs {
        if !defs.contains_key(&pos) {
            *result.refs.entry(name.to_owned()).or_default() += 1;
        }
    }
    result.defs.extend(defs.into_values());
    Ok(result)
}

#[cfg(any(
    feature = "repo-map-rust",
    feature = "repo-map-js-ts",
    feature = "repo-map-python",
    feature = "repo-map-go",
))]
fn signature<'tree>(mut decl: Node<'tree>, name: Node<'tree>, text: &str) -> String {
    // JS/TS tag queries overlap: an assignment or declarator can match in
    // addition to its declaration. Use the same source header either way.
    let mut start = decl.start_byte();
    if let Some(parent) = name
        .parent()
        .filter(|node| node.kind() == "variable_declarator")
    {
        if let Some(declaration) = parent
            .parent()
            .filter(|node| node.named_child(0) == Some(parent))
        {
            start = declaration.start_byte();
        }
        if let Some(value) = parent.child_by_field_name("value") {
            decl = value;
        }
    } else if matches!(decl.kind(), "assignment_expression" | "pair") {
        if let Some(value) = decl
            .child_by_field_name("right")
            .or_else(|| decl.child_by_field_name("value"))
        {
            decl = value;
        }
    }
    let end = decl
        .child_by_field_name("body")
        .or_else(|| {
            matches!(
                decl.kind(),
                "const_item" | "static_item" | "assignment" | "const_spec" | "var_spec"
            )
            .then(|| {
                decl.child_by_field_name("value")
                    .or_else(|| decl.child_by_field_name("right"))
            })
            .flatten()
        })
        .or_else(|| {
            decl.child_by_field_name("type")
                .filter(|node| matches!(node.kind(), "struct_type" | "interface_type"))
                .and_then(|node| node.child(1))
        })
        .map_or(decl.end_byte(), |body| body.start_byte())
        .max(name.end_byte());
    let end = crate::instructions::floor_boundary(text, end.min(start + 512));
    let header = text[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let header = header.trim_end_matches([' ', '=', ';']);
    let header = TraceStore::redact(header);
    if end < name.end_byte() || header.is_empty() {
        text[name.byte_range()].to_owned()
    } else if header.chars().count() > 220 {
        format!("{}…", header.chars().take(219).collect::<String>())
    } else {
        header
    }
}

fn render(
    snapshot: &Snapshot,
    access: Option<&crate::sandbox::WorkspaceAccess>,
    focus: &Focus,
    budget: usize,
    deadline: Instant,
) -> Option<View> {
    let files: Vec<_> = snapshot
        .files
        .iter()
        .filter(|(path, _)| access.is_none_or(|rules| rules.can_read(path)))
        .collect();
    let mut by_name = HashMap::<&str, Vec<usize>>::new();
    let mut preference = vec![1.0; files.len()];
    let symbols: BTreeSet<_> = focus.focus_symbols.iter().map(String::as_str).collect();
    let mentions: BTreeSet<_> = focus
        .mentions
        .split(|c: char| !c.is_alphanumeric() && !"/._-".contains(c))
        .map(|word| word.trim_end_matches('.'))
        .filter(|word| !word.is_empty())
        .collect();
    let mut focused = vec![false; files.len()];
    for (index, &(path, entry)) in files.iter().enumerate() {
        if expired(deadline) {
            return None;
        }
        let exact = focus.focus_paths.iter().any(|focus| {
            path == focus
                || path
                    .strip_prefix(focus)
                    .is_some_and(|rest| rest.starts_with('/'))
        }) || mentions.contains(path.as_str())
            || Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| mentions.contains(name));
        focused[index] = exact;
        if exact {
            preference[index] += 24.0;
        }
        if !entry.tags.defs.is_empty() {
            preference[index] += 1.0;
        }
        for def in &entry.tags.defs {
            let list = by_name.entry(&def.name).or_default();
            if list.last() != Some(&index) && list.len() <= 16 {
                list.push(index);
            }
            if symbols.contains(def.name.as_str()) {
                preference[index] += 12.0;
            }
        }
    }
    // Weighted file-to-file edges from references to definitions. Skip
    // highly ambiguous names and prefer distinct references over repeats.
    let mut edges = vec![BTreeMap::<usize, f64>::new(); files.len()];
    let mut incoming = HashMap::<&str, f64>::new();
    for (index, (_, entry)) in files.iter().enumerate() {
        if expired(deadline) {
            return None;
        }
        for (name, count) in &entry.tags.refs {
            let Some(defs) = by_name.get(name.as_str()).filter(|defs| defs.len() <= 16) else {
                continue;
            };
            let weight = f64::from(*count).sqrt() / defs.len() as f64;
            *incoming.entry(name).or_default() += weight * if focused[index] { 3.0 } else { 1.0 };
            for &target in defs {
                if target != index {
                    *edges[index].entry(target).or_default() += weight;
                }
            }
        }
    }
    for edge in &mut edges {
        let total: f64 = edge.values().sum();
        for weight in edge.values_mut() {
            *weight /= total;
        }
    }
    let mass: f64 = preference.iter().sum();
    for p in &mut preference {
        *p /= mass;
    }
    let mut rank = preference.clone();
    for _ in 0..16 {
        if expired(deadline) {
            return None;
        }
        let dangling: f64 = edges
            .iter()
            .zip(&rank)
            .filter(|(edge, _)| edge.is_empty())
            .map(|(_, score)| score)
            .sum();
        let mut next: Vec<_> = preference
            .iter()
            .map(|p| (0.15 + 0.85 * dangling) * p)
            .collect();
        for (index, edge) in edges.iter().enumerate() {
            for (&target, &weight) in edge {
                next[target] += 0.85 * rank[index] * weight;
            }
        }
        rank = next;
    }
    let mut order: Vec<_> = (0..files.len()).collect();
    order.sort_by(|&a, &b| rank[b].total_cmp(&rank[a]).then(a.cmp(&b)));
    let mut text = String::new();
    let mut tokens = 0;
    let (mut shown_files, mut shown_definitions) = (0, 0);
    for index in order {
        if expired(deadline) {
            return None;
        }
        let (path, entry) = files[index];
        let heading = format!("{}:\n", TraceStore::redact(path));
        let cost = line_cost(&heading);
        if tokens + cost > budget {
            continue;
        }
        let mut defs: Vec<_> = entry.tags.defs.iter().collect();
        let score = |def: &Definition| {
            incoming.get(def.name.as_str()).copied().unwrap_or(0.0)
                + if symbols.contains(def.name.as_str()) {
                    200.0
                } else {
                    0.0
                }
        };
        defs.sort_by(|a, b| score(b).total_cmp(&score(a)).then(a.line.cmp(&b.line)));
        let mut body = String::new();
        // Keep any one file from dominating a general map. Focus can request
        // more detail; in every case the same global budget still applies.
        let limit = if focused[index] { 24 } else { 8 };
        let mut count = 0;
        let mut body_cost = 0;
        for def in defs {
            if count >= limit {
                break;
            }
            let line = format!("  {}: {}\n", def.line, def.signature);
            let line_cost = line_cost(&line);
            if tokens + cost + body_cost + line_cost > budget {
                continue;
            }
            body.push_str(&line);
            body_cost += line_cost;
            count += 1;
        }
        // Once a high-ranked definition fits, keep it in preference to
        // spending the last tokens on a heading with no matching detail.
        if count == 0 && !entry.tags.defs.is_empty() && !text.is_empty() {
            continue;
        }
        text.push_str(&heading);
        text.push_str(&body);
        tokens += cost + body_cost;
        shown_files += 1;
        shown_definitions += count;
    }
    Some(View::Available {
        revision: snapshot.head.clone(),
        content_revision: snapshot.content_revision.clone(),
        built_at: snapshot.built_at,
        indexed_files: files.len(),
        indexed_definitions: files.iter().map(|(_, entry)| entry.tags.defs.len()).sum(),
        shown_files,
        shown_definitions,
        tokens: crate::compaction::estimate_tokens(&text),
        budget,
        partial: snapshot.partial,
        semantic_coverage: SEMANTIC_COVERAGE,
        semantic_languages: SEMANTIC_LANGUAGES,
        text,
    })
}

fn line_cost(line: &str) -> usize {
    // Line costs add up to an upper bound on the meter's estimate, including
    // the whitespace between lines. Do not cut a signature to fit.
    line.split_whitespace()
        .count()
        .max(line.chars().count().div_ceil(4))
}

#[cfg(test)]
mod tests {
    use super::{budget, get, Focus, View};
    use crate::fixture::DisposableRepo;
    use crate::sandbox::{
        AgentWorkspaceRules, ProjectSettings, Sandbox, WorkspaceMode, WorkspaceRules,
    };
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(60);

    fn managed_settings(rules: WorkspaceRules) -> ProjectSettings {
        let mut settings = ProjectSettings::default();
        settings.sandbox.workspace = WorkspaceMode::Managed;
        settings.sandbox.workspace_rules = rules;
        settings
    }

    fn fixture(label: &str) -> (DisposableRepo, std::path::PathBuf) {
        let repo = DisposableRepo::new(label);
        let state = repo
            .root
            .with_file_name(format!("{label}-state-{}", uuid::Uuid::new_v4()));
        (repo, state)
    }

    fn rendered_text(view: View) -> String {
        match view {
            View::Available { text, .. } => text,
            other => panic!("the map must be available: {other:?}"),
        }
    }

    /// t_961c731c: the map reveals only the files the effective read policy
    /// admits, on the fresh path and the cached path alike.
    #[test]
    fn the_map_filters_unreadable_files_on_fresh_and_cached_paths() {
        let (repo, state) = fixture("repo-map-policy");
        let sandbox = Sandbox {
            settings: managed_settings(WorkspaceRules {
                read: vec!["app.rs".to_owned()],
                ..Default::default()
            }),
            state_dir: Some(state),
            ..Default::default()
        };
        let root = repo.root.canonicalize().unwrap();
        // Round 1 indexes fresh; round 2 reads the cache the first wrote.
        for round in 0..2 {
            let text = rendered_text(get(
                &root,
                sandbox.clone(),
                Focus::default(),
                budget(Some(2048), None),
                WAIT,
            ));
            assert!(text.contains("app.rs:"), "round {round}: {text}");
            assert!(!text.contains("parser.rs:"), "round {round}: {text}");
            assert!(!text.contains("config.rs:"), "round {round}: {text}");
        }
    }

    /// t_961c731c: an unresolvable policy omits the map instead of leaking
    /// the whole checkout.
    #[test]
    fn an_unresolvable_policy_omits_the_map() {
        let (repo, state) = fixture("repo-map-bad-policy");
        let sandbox = Sandbox {
            settings: managed_settings(WorkspaceRules {
                read: vec!["[".to_owned()],
                ..Default::default()
            }),
            state_dir: Some(state),
            ..Default::default()
        };
        let root = repo.root.canonicalize().unwrap();
        let view = get(
            &root,
            sandbox,
            Focus::default(),
            budget(Some(2048), None),
            WAIT,
        );
        match view {
            View::Unavailable { .. } => {}
            other => panic!("an invalid policy must omit the map: {other:?}"),
        }
    }

    /// t_961c731c: the agent's own read rules narrow the map below the
    /// project rules.
    #[test]
    fn agent_read_rules_narrow_the_map_further() {
        let (repo, state) = fixture("repo-map-agent");
        let rules = WorkspaceRules {
            read: vec![
                "app.rs".to_owned(),
                "parser.rs".to_owned(),
                "config.rs".to_owned(),
            ],
            agents: [(
                "scout".to_owned(),
                AgentWorkspaceRules {
                    read: vec!["app.rs".to_owned()],
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let sandbox = Sandbox {
            settings: managed_settings(rules),
            state_dir: Some(state),
            agent: Some("scout".to_owned()),
            ..Default::default()
        };
        let root = repo.root.canonicalize().unwrap();
        let text = rendered_text(get(
            &root,
            sandbox,
            Focus::default(),
            budget(Some(2048), None),
            WAIT,
        ));
        assert!(text.contains("app.rs:"), "{text}");
        assert!(!text.contains("parser.rs:"), "{text}");
        assert!(!text.contains("config.rs:"), "{text}");
    }

    #[cfg(target_os = "linux")]
    fn stamp_of(path: &std::path::Path) -> serde_json::Value {
        serde_json::to_value(super::stamp(&std::fs::metadata(path).unwrap())).unwrap()
    }

    #[cfg(target_os = "linux")]
    fn cache_file(state: &std::path::Path) -> std::path::PathBuf {
        std::fs::read_dir(state.join("repo-maps"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_edit_in_the_same_timestamp_tick_is_read_again() {
        let (repo, state) = fixture("repo-map-tick");
        let sandbox = Sandbox {
            state_dir: Some(state.clone()),
            ..Default::default()
        };
        let root = repo.root.canonicalize().unwrap();
        let map = || {
            rendered_text(get(
                &root,
                sandbox.clone(),
                Focus::default(),
                budget(Some(2048), None),
                WAIT,
            ))
        };
        std::fs::write(root.join("app.rs"), "pub fn before_edit() {}\n").unwrap();
        assert!(map().contains("before_edit"));
        std::fs::write(root.join("app.rs"), "pub fn after_edits() {}\n").unwrap();
        // As if both writes had the same times: a recorded stamp is current.
        let cache = cache_file(&state);
        let mut saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        let entry = &mut saved["files"]["app.rs"]["stamp"];
        if !entry.is_null() {
            *entry = stamp_of(&root.join("app.rs"));
        }
        std::fs::write(&cache, serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(map().contains("after_edits"));
        // A file that did not change for a while keeps its cache entry.
        std::thread::sleep(Duration::from_millis(2_100));
        map();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        assert!(!saved["files"]["app.rs"]["stamp"].is_null());
    }
}
