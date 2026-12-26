//! Workspace and terminal checkpoints. Git owns the file object format, but none of the
//! project repository's index, refs, settings, hooks, or filters are used.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
#[cfg(unix)]
use rustix::fs::{self as at, AtFlags, FileType, Mode, OFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use uuid::Uuid;

const FILE_LIMIT: u64 = 2 * 1024 * 1024;
const TREE_LIMIT: u64 = 64 * 1024 * 1024;
const DIFF_LIMIT: usize = 192 * 1024;
const KEEP_DAYS: i64 = 7;
const KEEP_COUNT: u32 = 200;

type Result<T> = std::result::Result<T, String>;
fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

/// The null device each platform's Git reads as an empty file. The snapshot
/// repo must never pick up a user or system Git config, attributes file or
/// hook definition.
#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";

/// Windows canonicalization returns extended-length `\\?\` paths, which Git
/// does not accept as GIT_DIR or GIT_WORK_TREE. Strip the prefix so the
/// snapshot repo paths stay in the normal drive-letter form; a UNC path
/// keeps its `\\server\share` form. A path long enough to genuinely need
/// the prefix keeps it and Git reports the failure, as it must.
fn normalize(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy().into_owned();
        if let Some(stripped) = text.strip_prefix("\\\\?\\UNC\\") {
            return PathBuf::from(format!("\\\\{stripped}"));
        }
        if let Some(stripped) = text.strip_prefix("\\\\?\\") {
            return PathBuf::from(stripped);
        }
    }
    path
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Clone, Copy)]
pub struct RunScope<'a> {
    pub store: &'a Checkpoints,
    pub session: Option<&'a str>,
    pub card: Option<(&'a str, &'a str)>,
    pub message_index: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Checkpoint {
    pub id: String,
    pub session_id: Option<String>,
    pub card_id: Option<String>,
    pub attempt_id: Option<String>,
    pub message_index: Option<i64>,
    pub step: usize,
    pub tree: String,
    pub created_at: String,
    pub tool: String,
    pub changed: Vec<String>,
    pub terminal_state_id: Option<String>,
    #[serde(skip)]
    pub(crate) root: PathBuf,
    #[serde(skip)]
    after: Option<String>,
}

#[derive(Default)]
pub(crate) struct CardChanges {
    pub(crate) diff: String,
    pub(crate) truncated: bool,
    pub(crate) paths: Vec<String>,
    pub(crate) interrupted: bool,
    /// Why the comparison is not complete.
    pub(crate) gaps: Vec<String>,
}

const CAPPED: &str = "The folder is larger than the 64 MiB snapshot limit. Changes to files over the limit are not shown.";
const EXPIRED: &str = "Older steps of this card expired. Their changes are not shown.";

#[derive(Debug, Default, Serialize)]
pub struct RestoreReport {
    pub restored: Vec<String>,
    pub kept: Vec<String>,
    pub conflicts: Vec<String>,
}

#[derive(Serialize)]
pub struct Preview {
    pub diff: String,
    pub truncated: bool,
    #[serde(flatten)]
    pub report: RestoreReport,
}

#[derive(Serialize)]
pub struct Stats {
    pub checkpoints: i64,
    pub workspaces: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Blob {
    mode: u32,
    oid: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Change {
    want: Option<Blob>,
    expected: Option<Blob>,
    #[serde(default)]
    intervening: Option<Option<Blob>>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub(crate) root: PathBuf,
    changes: BTreeMap<String, Change>,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    terminal: Option<crate::terminal::Snapshot>,
}

impl Plan {
    pub(crate) fn merge(&mut self, previous: Self) {
        if self.root.as_os_str().is_empty() {
            self.root = previous.root;
        }
        #[cfg(target_os = "linux")]
        if previous.terminal.is_some() {
            self.terminal = previous.terminal;
        }
        for (path, change) in previous.changes {
            self.changes.entry(path).or_insert(change);
        }
    }
}

struct Capture {
    tree: String,
    skipped: BTreeSet<String>,
    /// The size limit of a snapshot left files out.
    capped: bool,
}

impl Capture {
    fn skipped(&self, path: &str) -> bool {
        self.skipped.contains(path)
            || path
                .match_indices('/')
                .any(|(end, _)| self.skipped.contains(&path[..=end]))
    }
}

struct Pending {
    id: String,
    before: Capture,
}

pub struct Lease<'a>(&'a Checkpoints, String);
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.active.lock() {
            active.remove(&self.1);
        }
    }
}

pub struct Checkpoints {
    dir: PathBuf,
    conn: Mutex<Connection>,
    active: Mutex<HashSet<String>>,
}

const COLUMNS: &str =
    "id, session_id, card_id, attempt_id, message_index, step, before_tree, created_at,
     tool, changed, root, after_tree,
     (SELECT id FROM checkpoint_terminal_states WHERE id=checkpoints.id)";

impl Checkpoints {
    pub fn open(state: &Path) -> Result<Self> {
        let dir = state.join("snapshots");
        crate::owner_only::create_dir(&dir, true).map_err(error)?;
        let dir = normalize(dir.canonicalize().map_err(error)?);
        let conn = Connection::open(dir.join("checkpoints.db")).map_err(error)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS checkpoints (
                 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, root TEXT NOT NULL,
                 session_id TEXT, card_id TEXT, attempt_id TEXT, message_index INTEGER,
                 step INTEGER NOT NULL, before_tree TEXT NOT NULL, after_tree TEXT,
                 created_at TEXT NOT NULL, tool TEXT NOT NULL, changed TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS checkpoints_session ON checkpoints (session_id, seq);
             CREATE INDEX IF NOT EXISTS checkpoints_card ON checkpoints (card_id, seq);
             CREATE TABLE IF NOT EXISTS checkpoint_card_notes (card_id TEXT NOT NULL, note TEXT NOT NULL, PRIMARY KEY (card_id, note));
             CREATE TABLE IF NOT EXISTS checkpoint_terminal_states (id TEXT PRIMARY KEY, state TEXT NOT NULL);",
        )
        .map_err(error)?;
        Ok(Self {
            dir,
            conn: Mutex::new(conn),
            active: Mutex::new(HashSet::new()),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(error)
    }

    fn lease(&self, key: String) -> Result<Lease<'_>> {
        if !self.active.lock().map_err(error)?.insert(key.clone()) {
            return Err("A run or restore is already active for this workspace or session.".into());
        }
        Ok(Lease(self, key))
    }

    pub(crate) fn session_lease(&self, id: &str) -> Result<Lease<'_>> {
        self.lease(format!("session:{id}"))
    }

    fn workspace_lease(&self, root: &Path) -> Result<Lease<'_>> {
        self.lease(format!("workspace:{}", root.display()))
    }

    pub(crate) fn capture_tool<T>(
        &self,
        scope: RunScope<'_>,
        root: &Path,
        step: usize,
        tool: &str,
        run: impl FnOnce() -> T,
    ) -> Result<T> {
        let root = normalize(fs::canonicalize(root).map_err(error)?);
        if self.dir.canonicalize().map_err(error)?.starts_with(&root) {
            return Err("The workspace contains the controller snapshot store.".into());
        }
        let _lease = self.workspace_lease(&root)?;
        let repo = self.repo(&root);
        #[cfg(target_os = "linux")]
        let terminal = scope
            .session
            .map(|session| {
                crate::terminal::snapshot(self.dir.parent().expect("state directory"), session)
            })
            .transpose()?;
        let pending = {
            let mut conn = self.lock()?;
            let tx = conn.transaction().map_err(error)?;
            repo.init()?;
            let before = repo.capture()?;
            let id = format!("cp-{}", Uuid::new_v4());
            repo.pin(&id, "before", &before.tree)?;
            let (card, attempt) = scope.card.unzip();
            if let Some(card) = card.filter(|_| before.capped) {
                Self::note(&tx, card, CAPPED)?;
            }
            let step = if let Some(index) = scope.message_index {
                tx.query_row(
                    "SELECT coalesce(max(step) + 1, 0) FROM checkpoints WHERE session_id=?1 AND message_index=?2",
                    params![scope.session, index], |row| row.get::<_, i64>(0),
                ).map_err(error)?
            } else {
                step as i64
            };
            tx.execute(
                "INSERT INTO checkpoints (id, root, session_id, card_id, attempt_id,
                    message_index, step, before_tree, created_at, tool, changed)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'[]')",
                params![
                    id,
                    root.to_str().ok_or("workspace path is not UTF-8")?,
                    scope.session,
                    card,
                    attempt,
                    scope.message_index,
                    step,
                    before.tree,
                    Utc::now().to_rfc3339(),
                    tool
                ],
            )
            .map_err(error)?;
            #[cfg(target_os = "linux")]
            if let Some(terminal) = terminal {
                tx.execute(
                    "INSERT INTO checkpoint_terminal_states VALUES (?1, ?2)",
                    params![id, serde_json::to_string(&terminal).map_err(error)?],
                )
                .map_err(error)?;
            }
            tx.commit().map_err(error)?;
            Pending { id, before }
        };
        let result = run();
        // Even a failing tool could have changed files. A missing after
        // snapshot must never be treated as proof that a path is safe.
        let finished = (|| {
            let conn = self.lock()?;
            let after = repo.capture()?;
            if let Some((card, _)) = scope.card.filter(|_| after.capped) {
                Self::note(&conn, card, CAPPED)?;
            }
            let changed = repo.changes(&pending.before, &after)?;
            repo.pin(&pending.id, "after", &after.tree)?;
            conn.execute(
                "UPDATE checkpoints SET after_tree=?1, changed=?2 WHERE id=?3",
                params![
                    after.tree,
                    serde_json::to_string(&changed).map_err(error)?,
                    pending.id
                ],
            )
            .map_err(error)?;
            Ok::<_, String>(())
        })();
        if let Err(err) = finished {
            eprintln!("Checkpoint {} has no after snapshot: {err}", pending.id);
        }
        Ok(result)
    }

    fn repo(&self, root: &Path) -> Repo {
        let key = Sha256::digest(root.as_os_str().as_encoded_bytes());
        Repo {
            dir: self.dir.join(format!("{}.git", hex(&key))),
            root: root.to_path_buf(),
        }
    }

    fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Checkpoint> {
        let json: String = row.get(9)?;
        let changed = serde_json::from_str(&json).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(err))
        })?;
        Ok(Checkpoint {
            id: row.get(0)?,
            session_id: row.get(1)?,
            card_id: row.get(2)?,
            attempt_id: row.get(3)?,
            message_index: row.get(4)?,
            step: row.get::<_, u32>(5)? as usize,
            tree: row.get(6)?,
            created_at: row.get(7)?,
            tool: row.get(8)?,
            changed,
            root: PathBuf::from(row.get::<_, String>(10)?),
            after: row.get(11)?,
            terminal_state_id: row.get(12)?,
        })
    }

    fn select(
        conn: &Connection,
        clause: &str,
        values: impl rusqlite::Params,
    ) -> Result<Vec<Checkpoint>> {
        let mut stmt = conn
            .prepare(&format!("SELECT {COLUMNS} FROM checkpoints {clause}"))
            .map_err(error)?;
        let rows = stmt.query_map(values, Self::row).map_err(error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(error)
    }

    pub fn list(&self, session: Option<&str>, card: Option<&str>) -> Result<Vec<Checkpoint>> {
        let conn = self.lock()?;
        match (session, card) {
            (Some(id), None) => Self::select(
                &conn,
                "WHERE session_id=?1 AND card_id IS NULL ORDER BY seq DESC",
                [id],
            ),
            (None, Some(id)) => Self::select(&conn, "WHERE card_id=?1 ORDER BY seq DESC", [id]),
            _ => Err("Specify one session or card.".into()),
        }
    }

    pub fn get(&self, id: &str) -> Result<Option<Checkpoint>> {
        self.lock()?
            .query_row(
                &format!("SELECT {COLUMNS} FROM checkpoints WHERE id=?1"),
                [id],
                Self::row,
            )
            .optional()
            .map_err(error)
    }

    fn plan(&self, rows: &[Checkpoint]) -> Result<Plan> {
        let Some(first) = rows.last() else {
            return Ok(Plan::default());
        };
        let repo = self.repo(&first.root);
        repo.verify_root()?;
        let mut changes: BTreeMap<String, Change> = BTreeMap::new();
        for row in rows.iter().rev() {
            if row.root != first.root {
                return Err(
                    "The workspace changed since this turn. Restore each workspace separately."
                        .into(),
                );
            }
            let after = row
                .after
                .as_ref()
                .ok_or("A step did not finish its checkpoint.")?;
            if row.changed.is_empty() {
                continue;
            }
            let before = repo.tree(&row.tree)?;
            let after = repo.tree(after)?;
            for path in &row.changed {
                let want = before.get(path).cloned();
                let expected = after.get(path).cloned();
                changes
                    .entry(path.clone())
                    .and_modify(|change| {
                        // There was a write between tool calls that is not
                        // attributed to this run. The last tool saw those
                        // bytes as its baseline, so stop rewinding this path
                        // at that point unless the operator forces it.
                        if change.expected != want {
                            change.intervening = Some(want.clone());
                        }
                        change.expected = expected.clone();
                    })
                    .or_insert_with(|| Change {
                        want,
                        expected,
                        intervening: None,
                    });
            }
        }
        changes.retain(|_, change| change.want != change.expected || change.intervening.is_some());
        Ok(Plan {
            root: first.root.clone(),
            changes,
            ..Plan::default()
        })
    }

    /// The files that the tool calls of a card changed. Each file is compared
    /// from before the first call that changed it to after the last one, so
    /// that other writes are not shown as work of the card.
    pub(crate) fn card_changes(&self, card: &str) -> Result<CardChanges> {
        let rows = self.list(None, Some(card))?;
        let mut gaps: BTreeSet<String> = {
            let conn = self.lock()?;
            let mut query = conn
                .prepare("SELECT note FROM checkpoint_card_notes WHERE card_id=?1")
                .map_err(error)?;
            let notes = query.query_map([card], |row| row.get(0)).map_err(error)?;
            notes.collect::<rusqlite::Result<_>>().map_err(error)?
        };
        let mut changes = CardChanges::default();
        if let Some(first) = rows.last() {
            let repo = self.repo(&first.root);
            let _lease = self.workspace_lease(&first.root)?;
            let _conn = self.lock()?;
            let mut before = BTreeMap::new();
            let mut after = BTreeMap::new();
            // The rows are newest first.
            for row in rows.iter().rev() {
                if row.root != first.root {
                    gaps.insert("The project folder moved between two steps. Only the changes in the first folder are shown.".into());
                    continue;
                }
                let Some(end) = &row.after else {
                    gaps.insert("A step did not finish its snapshot, for example at a restart. Its changes are not shown.".into());
                    continue;
                };
                if row.changed.is_empty() {
                    continue;
                }
                let (start, end) = (repo.tree(&row.tree)?, repo.tree(end)?);
                for path in &row.changed {
                    let was = start.get(path).cloned();
                    match after.get(path) {
                        Some(left) => changes.interrupted |= *left != was,
                        None => {
                            before.insert(path.clone(), was);
                        }
                    }
                    after.insert(path.clone(), end.get(path).cloned());
                }
            }
            let (diff, truncated) = repo.diff(&repo.tree_of(&before)?, &repo.tree_of(&after)?)?;
            changes.diff = diff;
            changes.truncated = truncated;
            changes.paths = after.into_keys().collect();
        }
        changes.gaps = gaps.into_iter().collect();
        Ok(changes)
    }

    fn note(conn: &Connection, card: &str, note: &str) -> Result<()> {
        conn.execute(
            "INSERT OR IGNORE INTO checkpoint_card_notes VALUES (?1, ?2)",
            [card, note],
        )
        .map(|_| ())
        .map_err(error)
    }

    pub(crate) fn card_rows(&self, selected: &Checkpoint) -> Result<Vec<Checkpoint>> {
        let conn = self.lock()?;
        Self::select(&conn,
            "WHERE attempt_id=?1 AND seq >= (SELECT seq FROM checkpoints WHERE id=?2) ORDER BY seq DESC",
            params![selected.attempt_id, selected.id])
    }

    pub(crate) fn card_preview(&self, selected: &Checkpoint) -> Result<Preview> {
        self.preview(Some(selected), self.card_rows(selected)?)
    }

    pub(crate) fn preview(
        &self,
        checkpoint: Option<&Checkpoint>,
        rows: Vec<Checkpoint>,
    ) -> Result<Preview> {
        let Some(checkpoint) = checkpoint else {
            return Ok(Preview {
                diff: String::new(),
                truncated: false,
                report: RestoreReport::default(),
            });
        };
        let _lease = self.workspace_lease(&checkpoint.root)?;
        let _conn = self.lock()?;
        let plan = self.plan(&rows)?;
        let repo = self.repo(&checkpoint.root);
        repo.verify_root()?;
        let current = repo.capture()?;
        let diff = repo.diff(&current.tree, &checkpoint.tree);
        let cleanup = repo.run(["prune", "--expire=now"], None);
        let (diff, truncated) = diff?;
        cleanup?;
        let report = self.apply(&plan, false, true)?.0;
        Ok(Preview {
            diff,
            truncated,
            report,
        })
    }

    pub(crate) fn restore(
        &self,
        rows: Vec<Checkpoint>,
        force: bool,
    ) -> Result<(RestoreReport, Plan)> {
        let Some(first) = rows.last() else {
            return Ok(Default::default());
        };
        let _lease = self.workspace_lease(&first.root)?;
        let conn = self.lock()?;
        let (report, reverse) = self.apply(&self.plan(&rows)?, force, false)?;
        #[cfg(target_os = "linux")]
        let reverse = if let Some(id) = first.terminal_state_id.as_deref() {
            let mut reverse = reverse;
            let state_dir = self.dir.parent().expect("state directory");
            let data: String = conn
                .query_row(
                    "SELECT state FROM checkpoint_terminal_states WHERE id=?1",
                    [id],
                    |row| row.get(0),
                )
                .map_err(error)?;
            let target: crate::terminal::Snapshot = serde_json::from_str(&data).map_err(error)?;
            reverse.terminal = Some(target.capture_current(state_dir)?);
            target.restore(state_dir)?;
            reverse
        } else {
            reverse
        };
        let _ = &conn;
        Ok((report, reverse))
    }

    pub(crate) fn redo(&self, plan: &Plan, force: bool) -> Result<RestoreReport> {
        let mut report = RestoreReport::default();
        if !plan.changes.is_empty() {
            let _lease = self.workspace_lease(&plan.root)?;
            let _conn = self.lock()?;
            self.repo(&plan.root).check_redo_objects(plan)?;
            report = self.apply(plan, force, false)?.0;
        }
        #[cfg(target_os = "linux")]
        if let Some(terminal) = &plan.terminal {
            terminal.restore(self.dir.parent().expect("state directory"))?;
        }
        Ok(report)
    }

    fn apply(&self, plan: &Plan, force: bool, dry: bool) -> Result<(RestoreReport, Plan)> {
        let mut report = RestoreReport::default();
        let mut redo = Plan {
            root: plan.root.clone(),
            ..Plan::default()
        };
        if plan.changes.is_empty() {
            return Ok((report, redo));
        }
        let repo = self.repo(&plan.root);
        repo.verify_root()?;
        #[cfg(unix)]
        let root = at::open(&plan.root, DIR, Mode::empty()).map_err(error)?;
        #[cfg(windows)]
        let root = crate::windows_paths::Dir::open_root(&plan.root).map_err(error)?;
        // Clear removed paths first, so a file may become a directory.
        let want_for = |change: &Change| {
            if force {
                change.want.clone()
            } else {
                change.intervening.as_ref().unwrap_or(&change.want).clone()
            }
        };
        let order = plan
            .changes
            .iter()
            .rev()
            .filter(|(_, change)| want_for(change).is_none())
            .chain(
                plan.changes
                    .iter()
                    .filter(|(_, change)| want_for(change).is_some()),
            );
        for (path, change) in order {
            let want = want_for(change);
            let current = repo.current(&root, path);
            let restored = match current {
                Ok(current) if current == want => {
                    // If the path used to contain an intervening edit and
                    // now matches it, report why it was not rewound farther.
                    if !force && change.intervening.is_some() && want != change.want {
                        report.conflicts.push(path.clone());
                    }
                    if want != change.expected {
                        report.kept.push(path.clone());
                    }
                    continue;
                }
                Ok(current) if force || current == change.expected => {
                    let written = dry || repo.write(&root, path, want.as_ref()).is_ok();
                    if written {
                        redo.changes.insert(
                            path.clone(),
                            Change {
                                want: change.expected.clone(),
                                expected: want.clone(),
                                intervening: None,
                            },
                        );
                    }
                    written
                }
                _ => false,
            };
            if restored {
                report.restored.push(path.clone());
                if !force && change.intervening.is_some() && want != change.want {
                    report.conflicts.push(path.clone());
                }
            } else {
                report.kept.push(path.clone());
                report.conflicts.push(path.clone());
            }
        }
        report.restored.sort();
        report.kept.sort();
        report.conflicts.sort();
        Ok((report, redo))
    }

    /// Expire checkpoints older than a week, and keep at most 200 per scope.
    /// Refs and loose objects live only in the internal repos.
    pub fn prune(&self, now: DateTime<Utc>) -> Result<usize> {
        let conn = self.lock()?;
        let old = Self::select(&conn,
            "WHERE seq IN (
                SELECT seq FROM (
                    SELECT seq, created_at,
                    row_number() OVER (PARTITION BY coalesce(attempt_id,session_id) ORDER BY seq DESC) AS rank
                    FROM checkpoints
                ) WHERE created_at < ?1 OR rank > ?2
            )", params![(now - Duration::days(KEEP_DAYS)).to_rfc3339(), KEEP_COUNT])?;
        let mut n = 0;
        for row in old {
            let Ok(_lease) = self.workspace_lease(&row.root) else {
                continue;
            };
            let repo = self.repo(&row.root);
            let repo = Repo {
                root: self.dir.clone(),
                ..repo
            };
            repo.unpin(&row.id, "before")?;
            repo.unpin(&row.id, "after")?;
            if let Some(card) = &row.card_id {
                Self::note(&conn, card, EXPIRED)?;
            }
            n += conn
                .execute("DELETE FROM checkpoints WHERE id=?1", [&row.id])
                .map_err(error)?;
            conn.execute(
                "DELETE FROM checkpoint_terminal_states WHERE id=?1",
                [&row.id],
            )
            .map_err(error)?;
        }
        for entry in fs::read_dir(&self.dir).map_err(error)? {
            let path = entry.map_err(error)?.path();
            if path.extension().is_some_and(|ext| ext == "git") && path.is_dir() {
                let repo = Repo {
                    dir: path,
                    root: self.dir.clone(),
                };
                // The index is temporary. Refs are the durable roots.
                repo.run(["prune", "--expire=now"], None)?;
            }
        }
        Ok(n)
    }

    pub fn stats(&self) -> Result<Stats> {
        fn bytes(dir: &Path) -> std::io::Result<u64> {
            let mut total = 0;
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                total += if entry.file_type()?.is_dir() {
                    bytes(&entry.path())?
                } else {
                    entry.metadata()?.len()
                };
            }
            Ok(total)
        }
        let conn = self.lock()?;
        let checkpoints = conn
            .query_row("SELECT count(*) FROM checkpoints", [], |r| r.get(0))
            .map_err(error)?;
        let workspaces = fs::read_dir(&self.dir)
            .map_err(error)?
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "git"))
            .count();
        Ok(Stats {
            checkpoints,
            workspaces,
            bytes: bytes(&self.dir).map_err(error)?,
        })
    }
}

struct Repo {
    dir: PathBuf,
    root: PathBuf,
}

impl Repo {
    fn git(&self) -> Command {
        let mut cmd = crate::execution::controller_git();
        // Do not inherit GIT_CONFIG_COUNT, GIT_COMMON_DIR, alternate objects,
        // external diff drivers, or user/system filter and hook definitions.
        if crate::platform::PlatformCapabilities::detect().git() == crate::platform::Git::System {
            cmd.env_clear().env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            );
        }
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_DIR", &self.dir)
            .env("GIT_WORK_TREE", &self.root)
            .args([
                "-c",
                "core.autocrlf=false",
                "-c",
                &format!("core.attributesFile={NULL_DEVICE}"),
            ])
            .current_dir(&self.root);
        cmd
    }

    fn run<const N: usize>(&self, args: [&str; N], input: Option<&[u8]>) -> Result<Vec<u8>> {
        self.run_in(None, args, input)
    }

    fn run_in<const N: usize>(
        &self,
        index: Option<&Path>,
        args: [&str; N],
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        let mut cmd = self.git();
        if let Some(index) = index {
            cmd.env("GIT_INDEX_FILE", index);
        }
        cmd.args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut child = cmd.spawn().map_err(error)?;
        let (out, sent) = std::thread::scope(|scope| {
            let sent = input.map(|input| {
                let mut stdin = child.stdin.take().expect("piped input");
                scope.spawn(move || stdin.write_all(input))
            });
            (
                child.wait_with_output(),
                sent.map(|sent| sent.join().expect("Git input writer")),
            )
        });
        let out = out.map_err(error)?;
        if !out.status.success() {
            return Err(format!(
                "Snapshot Git {}: {}",
                args[0],
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        if let Some(sent) = sent {
            sent.map_err(error)?;
        }
        Ok(out.stdout)
    }

    fn init(&self) -> Result<()> {
        if !self.dir.join("HEAD").exists() {
            // Explicit work-tree and no template: init only touches the state dir.
            self.run(
                ["init", "--quiet", "--template=", "--object-format=sha256"],
                None,
            )?;
        }
        // Keep exact bytes (including CRLF and legacy encodings), not the
        // worktree's attribute conversions. info/attributes has precedence.
        fs::create_dir_all(self.dir.join("info")).map_err(error)?;
        fs::write(
            self.dir.join("info/attributes"),
            "* -filter -text -crlf -ident !eol !working-tree-encoding\n",
        )
        .map_err(error)
    }

    fn verify_root(&self) -> Result<()> {
        if normalize(fs::canonicalize(&self.root).map_err(error)?) != self.root {
            return Err("The checkpoint workspace moved.".into());
        }
        Ok(())
    }

    #[cfg(unix)]
    fn capture(&self) -> Result<Capture> {
        let index = self.dir.join("index");
        match fs::remove_file(&index) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(error(err)),
        }
        let root = at::open(&self.root, DIR, Mode::empty()).map_err(error)?;
        let names = self.run(["ls-files", "--others", "--exclude-standard", "-z"], None)?;
        let ignored = self.run(
            [
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "-z",
            ],
            None,
        )?;
        let mut skipped = ignored
            .split(|b| *b == 0)
            .filter(|name| !name.is_empty())
            .filter_map(|name| std::str::from_utf8(name).ok().map(str::to_owned))
            .collect::<BTreeSet<_>>();
        let mut size = 0;
        let mut candidates = Vec::new();
        let mut capped = false;
        // A project with a Git base has its own ignore rules.
        let folder = !crate::folder_mode::has_git_base(&self.root);
        for name in names.split(|b| *b == 0).filter(|name| !name.is_empty()) {
            let Ok(name) = std::str::from_utf8(name) else {
                continue;
            };
            // Nested repositories appear with a trailing slash; never add a gitlink.
            if name.ends_with('/')
                || folder
                    && name
                        .split('/')
                        .any(|part| crate::folder_mode::GENERATED.contains(&part))
            {
                skipped.insert(name.to_owned());
                continue;
            }
            let Ok((parent, name_part)) = parent_at(&root, name, false) else {
                continue;
            };
            let Ok(info) = at::statat(&parent, name_part, AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            let len = info.st_size as u64;
            if !matches!(
                FileType::from_raw_mode(info.st_mode),
                FileType::RegularFile | FileType::Symlink
            ) || len > FILE_LIMIT
            {
                skipped.insert(name.to_owned());
                continue;
            }
            if size + len > TREE_LIMIT {
                capped = true;
                skipped.insert(name.to_owned());
                continue;
            }
            size += len;
            candidates.extend_from_slice(name.as_bytes());
            candidates.push(0);
        }
        if !candidates.is_empty() {
            self.run(
                ["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"],
                Some(&candidates),
            )?;
        }
        let tree = String::from_utf8(self.run(["write-tree"], None)?)
            .map_err(error)?
            .trim()
            .to_owned();
        fs::remove_file(index).map_err(error)?;
        Ok(Capture {
            tree,
            skipped,
            capped,
        })
    }

    #[cfg(windows)]
    fn capture(&self) -> Result<Capture> {
        let index = self.dir.join("index");
        match fs::remove_file(&index) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(error(err)),
        }
        let names = self.run(["ls-files", "--others", "--exclude-standard", "-z"], None)?;
        let ignored = self.run(
            [
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "-z",
            ],
            None,
        )?;
        let mut skipped = ignored
            .split(|b| *b == 0)
            .filter(|name| !name.is_empty())
            .filter_map(|name| std::str::from_utf8(name).ok().map(str::to_owned))
            .collect::<BTreeSet<_>>();
        let mut size = 0;
        let mut candidates = Vec::new();
        let mut capped = false;
        // A project with a Git base has its own ignore rules.
        let folder = !crate::folder_mode::has_git_base(&self.root);
        for name in names.split(|b| *b == 0).filter(|name| !name.is_empty()) {
            let Ok(name) = std::str::from_utf8(name) else {
                continue;
            };
            // Nested repositories appear with a trailing slash; never add a gitlink.
            if name.ends_with('/')
                || folder
                    && name
                        .split('/')
                        .any(|part| crate::folder_mode::GENERATED.contains(&part))
            {
                skipped.insert(name.to_owned());
                continue;
            }
            // The walk refuses reparse points and `.git` segments; a path it
            // rejects is never snapshotted, exactly as the Unix walk skips it.
            // The type and size check uses symlink metadata so a junction,
            // symlink or oversized file is skipped, never followed.
            if validated(name).is_err() {
                continue;
            }
            let Ok(info) = fs::symlink_metadata(self.root.join(name)) else {
                continue;
            };
            let len = info.len();
            if !(info.is_file() || info.is_symlink()) || len > FILE_LIMIT {
                skipped.insert(name.to_owned());
                continue;
            }
            if size + len > TREE_LIMIT {
                capped = true;
                skipped.insert(name.to_owned());
                continue;
            }
            size += len;
            candidates.extend_from_slice(name.as_bytes());
            candidates.push(0);
        }
        if !candidates.is_empty() {
            self.run(
                ["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"],
                Some(&candidates),
            )?;
        }
        let tree = String::from_utf8(self.run(["write-tree"], None)?)
            .map_err(error)?
            .trim()
            .to_owned();
        fs::remove_file(index).map_err(error)?;
        Ok(Capture {
            tree,
            skipped,
            capped,
        })
    }

    fn pin(&self, id: &str, point: &str, tree: &str) -> Result<()> {
        self.run(
            [
                "update-ref",
                &format!("refs/checkpoints/{id}/{point}"),
                tree,
            ],
            None,
        )
        .map(|_| ())
    }

    fn unpin(&self, id: &str, point: &str) -> Result<()> {
        self.run(
            [
                "update-ref",
                "-d",
                &format!("refs/checkpoints/{id}/{point}"),
            ],
            None,
        )
        .map(|_| ())
    }

    fn tree(&self, oid: &str) -> Result<BTreeMap<String, Blob>> {
        let out = self.run(["ls-tree", "-r", "-z", oid], None)?;
        let mut rows = BTreeMap::new();
        for row in out.split(|b| *b == 0).filter(|row| !row.is_empty()) {
            let row = std::str::from_utf8(row).map_err(error)?;
            let (header, path) = row.split_once('\t').ok_or("Invalid snapshot tree entry.")?;
            let mut parts = header.split(' ');
            let mode =
                u32::from_str_radix(parts.next().ok_or("Missing mode.")?, 8).map_err(error)?;
            if parts.next() == Some("blob") {
                let oid = parts.next().ok_or("Missing object id.")?.to_owned();
                rows.insert(path.to_owned(), Blob { mode, oid });
            }
        }
        Ok(rows)
    }

    fn changes(&self, before: &Capture, after: &Capture) -> Result<Vec<String>> {
        if before.tree == after.tree {
            return Ok(Vec::new());
        }
        let a = self.tree(&before.tree)?;
        let b = self.tree(&after.tree)?;
        let paths: BTreeSet<_> = a.keys().chain(b.keys()).collect();
        Ok(paths
            .into_iter()
            .filter(|path| {
                a.get(*path) != b.get(*path) && !before.skipped(path) && !after.skipped(path)
            })
            .cloned()
            .collect())
    }

    /// A tree that holds exactly these files, built in an index of its own.
    fn tree_of(&self, files: &BTreeMap<String, Option<Blob>>) -> Result<String> {
        let index = self.dir.join("card-index");
        match fs::remove_file(&index) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(error(err)),
        }
        let mut input = Vec::new();
        for (path, blob) in files {
            if let Some(blob) = blob {
                write!(input, "{:o} {}\t{path}\0", blob.mode, blob.oid).map_err(error)?;
            }
        }
        if !input.is_empty() {
            self.run_in(
                Some(&index),
                ["update-index", "-z", "--index-info"],
                Some(&input),
            )?;
        }
        let tree = self.run_in(Some(&index), ["write-tree"], None)?;
        let _ = fs::remove_file(index);
        Ok(String::from_utf8(tree).map_err(error)?.trim().to_owned())
    }

    fn diff(&self, current: &str, target: &str) -> Result<(String, bool)> {
        let mut child = self
            .git()
            .args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--no-color",
                current,
                target,
                "--",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(error)?;
        let mut bytes = Vec::new();
        let read = child
            .stdout
            .take()
            .expect("piped output")
            .take((DIFF_LIMIT + 1) as u64)
            .read_to_end(&mut bytes);
        let truncated = bytes.len() > DIFF_LIMIT;
        if truncated || read.is_err() {
            let _ = child.kill();
        }
        let status = child.wait().map_err(error)?;
        read.map_err(error)?;
        if !status.success() && !truncated {
            return Err("Could not read checkpoint diff.".into());
        }
        bytes.truncate(DIFF_LIMIT);
        Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
    }

    fn check_redo_objects(&self, plan: &Plan) -> Result<()> {
        let wants = plan
            .changes
            .values()
            .filter_map(|change| change.want.as_ref())
            .map(|blob| blob.oid.as_str())
            .collect::<BTreeSet<_>>();
        let mut input = wants.into_iter().collect::<Vec<_>>().join("\n");
        if input.is_empty() {
            return Ok(());
        }
        input.push('\n');
        let output = self.run(
            ["cat-file", "--batch-check=%(objecttype)"],
            Some(input.as_bytes()),
        )?;
        if !output
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .all(|line| line == b"blob")
        {
            return Err("The files needed for redo have expired.".into());
        }
        Ok(())
    }

    #[cfg(unix)]
    fn current(&self, root: &OwnedFd, path: &str) -> Result<Option<Blob>> {
        let (parent, name) = match parent_at(root, path, false) {
            Ok(value) => value,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(err) => return Err(error(err)),
        };
        let stat = match at::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(err) => return Err(error(err)),
        };
        let mode;
        let mut bytes = Vec::new();
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Symlink => {
                mode = 0o120000;
                bytes = at::readlinkat(&parent, name, Vec::new())
                    .map_err(error)?
                    .into_bytes();
            }
            FileType::RegularFile => {
                let fd = at::openat(
                    &parent,
                    name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                    Mode::empty(),
                )
                .map_err(error)?;
                let stat = at::fstat(&fd).map_err(error)?;
                if !FileType::from_raw_mode(stat.st_mode).is_file()
                    || stat.st_size as u64 > FILE_LIMIT
                {
                    return Err("Path is not eligible for a snapshot.".into());
                }
                mode = if stat.st_mode & 0o100 != 0 {
                    0o100755
                } else {
                    0o100644
                };
                fs::File::from(fd)
                    .take(FILE_LIMIT + 1)
                    .read_to_end(&mut bytes)
                    .map_err(error)?;
                if bytes.len() as u64 > FILE_LIMIT {
                    return Err("File exceeds the snapshot limit.".into());
                }
            }
            _ => return Err("Path is not a file.".into()),
        }
        let mut hasher = Sha256::new();
        hasher.update(format!("blob {}\0", bytes.len()).as_bytes());
        hasher.update(bytes);
        Ok(Some(Blob {
            mode,
            oid: hex(&hasher.finalize()),
        }))
    }

    #[cfg(windows)]
    fn current(&self, root: &crate::windows_paths::Dir, path: &str) -> Result<Option<Blob>> {
        let (dir, leaf) = match parent_at(root, path, false) {
            Ok(value) => value,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(error(err)),
        };
        let name = std::ffi::OsStr::new(&leaf);
        let Some(leaf) = crate::windows_paths::read_leaf(&dir, name, FILE_LIMIT).map_err(error)?
        else {
            return Ok(None);
        };
        let (mode, bytes) = match leaf {
            crate::windows_paths::Leaf::Symlink(target) => {
                let text = target.to_str().ok_or("symlink target is not UTF-8")?;
                (0o120000, text.as_bytes().to_vec())
            }
            // Windows has no execute bit and Git on Windows records regular
            // files as 100644, so a snapshot there never stores 100755.
            crate::windows_paths::Leaf::File(bytes) => (0o100644, bytes),
        };
        let mut hasher = Sha256::new();
        hasher.update(format!("blob {}\0", bytes.len()).as_bytes());
        hasher.update(bytes);
        Ok(Some(Blob {
            mode,
            oid: hex(&hasher.finalize()),
        }))
    }

    #[cfg(unix)]
    fn write(&self, root: &OwnedFd, path: &str, blob: Option<&Blob>) -> Result<()> {
        let (parent, name) = parent_at(root, path, blob.is_some()).map_err(error)?;
        let Some(blob) = blob else {
            return at::unlinkat(&parent, name, AtFlags::empty()).map_err(error);
        };
        let bytes = self.run(["cat-file", "blob", &blob.oid], None)?;
        let temp = format!(".entropy-restore-{}", Uuid::new_v4());
        let result = (|| {
            if blob.mode == 0o120000 {
                at::symlinkat(std::ffi::OsString::from_vec(bytes), &parent, &temp)
                    .map_err(error)?;
            } else {
                let fd = at::openat(
                    &parent,
                    &temp,
                    OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW,
                    Mode::from_raw_mode(blob.mode & 0o777),
                )
                .map_err(error)?;
                fs::File::from(fd).write_all(&bytes).map_err(error)?;
            }
            // Atomic leaf replacement, so neither symlinks nor hard links
            // can redirect a write to some other file.
            at::renameat(&parent, &temp, &parent, name).map_err(error)
        })();
        if result.is_err() {
            let _ = at::unlinkat(&parent, &temp, AtFlags::empty());
        }
        result
    }

    #[cfg(windows)]
    fn write(
        &self,
        root: &crate::windows_paths::Dir,
        path: &str,
        blob: Option<&Blob>,
    ) -> Result<()> {
        let (dir, leaf) = parent_at(root, path, blob.is_some()).map_err(error)?;
        let name = std::ffi::OsStr::new(&leaf);
        let Some(blob) = blob else {
            return crate::windows_paths::write_leaf(&dir, name, None).map_err(error);
        };
        let bytes = self.run(["cat-file", "blob", &blob.oid], None)?;
        let content = if blob.mode == 0o120000 {
            let target = std::str::from_utf8(&bytes).map_err(|_| "symlink target is not UTF-8")?;
            crate::windows_paths::Content::Symlink(std::path::Path::new(target))
        } else {
            crate::windows_paths::Content::File(&bytes)
        };
        // The leaf is replaced from the pinned parent handle, so neither
        // symlinks nor hard links can redirect a write to some other file.
        crate::windows_paths::write_leaf(&dir, name, Some(content)).map_err(error)
    }
}

#[cfg(unix)]
const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Why a captured path cannot be walked.
#[derive(Debug)]
enum WalkErr {
    /// Not a chain of plain names: no `..`, no absolute root, no prefix.
    Invalid,
    /// A `.git` segment: the snapshot must never enter a Git worktree.
    Protected,
}

/// Split a captured path into the parent components and the leaf name for
/// the walk. Every component must be a plain name and none may be `.git`
/// (case-insensitive), so a restore can never rewrite the project's own Git
/// directory or climb out of the workspace. Both platform walks share this
/// rule; only the handle mechanics below it differ.
fn validated(path: &str) -> std::result::Result<(Vec<&str>, &str), WalkErr> {
    let components: Vec<Component<'_>> = Path::new(path).components().collect();
    if components.is_empty() {
        return Err(WalkErr::Invalid);
    }
    let mut names = Vec::with_capacity(components.len());
    for component in &components {
        let Component::Normal(part) = component else {
            return Err(WalkErr::Invalid);
        };
        let text = part.to_str().ok_or(WalkErr::Invalid)?;
        if text.eq_ignore_ascii_case(".git") {
            return Err(WalkErr::Protected);
        }
        names.push(text);
    }
    let leaf = names.pop().ok_or(WalkErr::Invalid)?;
    Ok((names, leaf))
}

#[cfg(unix)]
fn parent_at<'a>(
    root: &OwnedFd,
    path: &'a str,
    create: bool,
) -> rustix::io::Result<(OwnedFd, &'a std::ffi::OsStr)> {
    let (parents, leaf) = validated(path).map_err(|err| match err {
        WalkErr::Invalid => rustix::io::Errno::INVAL,
        WalkErr::Protected => rustix::io::Errno::PERM,
    })?;
    let mut dir = at::openat(root, ".", DIR, Mode::empty())?;
    for part in parents {
        let part = std::ffi::OsStr::new(part);
        dir = match at::openat(&dir, part, DIR, Mode::empty()) {
            Err(rustix::io::Errno::NOENT) if create => {
                match at::mkdirat(&dir, part, Mode::from_raw_mode(0o755)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(err) => return Err(err),
                }
                at::openat(&dir, part, DIR, Mode::empty())?
            }
            other => other?,
        };
        // Do not enter a nested Git worktree through paths captured before it existed.
        match at::statat(&dir, ".git", AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => {}
            Ok(_) => return Err(rustix::io::Errno::PERM),
            Err(err) => return Err(err),
        }
    }
    Ok((dir, std::ffi::OsStr::new(leaf)))
}

#[cfg(windows)]
fn parent_at(
    root: &crate::windows_paths::Dir,
    path: &str,
    create: bool,
) -> std::io::Result<(crate::windows_paths::Dir, String)> {
    let (parents, leaf) = validated(path).map_err(|err| match err {
        WalkErr::Invalid => {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid snapshot path")
        }
        WalkErr::Protected => std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the path runs through a Git worktree",
        ),
    })?;
    // Re-open the root from its tracked path, then walk: every component
    // below opens relative to a pinned handle, so a path swap between
    // components cannot move the walk into another directory.
    let mut dir = root.try_clone()?;
    for part in parents {
        dir = dir.open_child(std::ffi::OsStr::new(part), create)?;
        // Do not enter a nested Git worktree through paths captured before it existed.
        if dir.has_entry(std::ffi::OsStr::new(".git"))? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "nested Git worktree",
            ));
        }
    }
    Ok((dir, leaf.to_owned()))
}

/// Narrow seams for the Windows-only integration test
/// `tests/windows_checkpoints.rs`; not part of the public API. They run the
/// same capture, restore and redo code paths the controller uses.
#[cfg(windows)]
pub fn seam_capture_tool(
    store: &Checkpoints,
    root: &Path,
    tool: &str,
    run: impl FnOnce(),
) -> Result<String> {
    let scope = RunScope {
        store,
        session: Some("w6-seam"),
        card: None,
        message_index: None,
    };
    store.capture_tool(scope, root, 1, tool, run)?;
    let rows = store.list(Some("w6-seam"), None)?;
    rows.first()
        .map(|row| row.id.clone())
        .ok_or_else(|| "no checkpoint recorded".to_owned())
}

#[cfg(windows)]
pub fn seam_restore(store: &Checkpoints, id: &str, force: bool) -> Result<RestoreReport> {
    let selected = store
        .get(id)?
        .ok_or_else(|| "checkpoint not found".to_owned())?;
    let rows = seam_rows(store, &selected)?;
    Ok(store.restore(rows, force)?.0)
}

#[cfg(windows)]
pub fn seam_undo_then_redo(
    store: &Checkpoints,
    id: &str,
) -> Result<(RestoreReport, RestoreReport)> {
    let selected = store
        .get(id)?
        .ok_or_else(|| "checkpoint not found".to_owned())?;
    let rows = seam_rows(store, &selected)?;
    let (report, reverse) = store.restore(rows, false)?;
    let redo = store.redo(&reverse, false)?;
    Ok((report, redo))
}

/// The rows a restore covers: a session checkpoint rewinds its session, a
/// card checkpoint its attempt. `card_rows` matches on `attempt_id`, which
/// is NULL for a session checkpoint, so the session path goes through
/// `list` instead.
#[cfg(windows)]
fn seam_rows(store: &Checkpoints, selected: &Checkpoint) -> Result<Vec<Checkpoint>> {
    match selected.session_id.as_deref() {
        Some(session) => store.list(Some(session), None),
        None => store.card_rows(selected),
    }
}

#[cfg(test)]
mod tests {
    use super::{validated, WalkErr};

    /// t_614: the stats walk sums every byte under the snapshots store by
    /// recursing the whole tree. Measure it at a realistic size so the
    /// cost of the health surface is known; the walk stays exact and is
    /// not cached.
    #[test]
    fn m614_checkpoint_stats_walk_measures_the_store() {
        let state =
            crate::types::scratch_root().join(format!("m614-checkpoints-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&state).unwrap();
        let store = super::Checkpoints::open(&state).unwrap();
        let snapshots = state.join("snapshots");
        for index in 0..1500u32 {
            let dir = snapshots.join(format!("w{}", index % 16));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("f{index}.bin")), [0u8; 4096]).unwrap();
        }
        let start = std::time::Instant::now();
        let stats = store.stats().unwrap();
        let elapsed = start.elapsed();
        assert_eq!(stats.checkpoints, 0);
        assert!(stats.bytes >= 1500 * 4096);
        println!(
            "m614 checkpoint stats walk: {elapsed:?} for {} workspace dirs and {} bytes",
            stats.workspaces, stats.bytes
        );
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn validated_accepts_plain_relative_paths() {
        assert_eq!(
            validated("notes.txt").unwrap(),
            (Vec::<&str>::new(), "notes.txt")
        );
        assert_eq!(
            validated("a/b/notes.txt").unwrap(),
            (vec!["a", "b"], "notes.txt")
        );
    }

    #[test]
    fn validated_refuses_worktrees_and_non_plain_components() {
        assert!(matches!(validated(".git/config"), Err(WalkErr::Protected)));
        assert!(matches!(validated("a/.git"), Err(WalkErr::Protected)));
        assert!(matches!(validated("a/.GIT/b"), Err(WalkErr::Protected)));
        assert!(matches!(validated("../outside"), Err(WalkErr::Invalid)));
        assert!(matches!(validated("/absolute"), Err(WalkErr::Invalid)));
        assert!(matches!(validated("a/../b"), Err(WalkErr::Invalid)));
        assert!(matches!(validated(""), Err(WalkErr::Invalid)));
    }
}
