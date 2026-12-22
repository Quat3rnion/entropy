#![cfg(target_os = "linux")]
//! M6.3: the private ephemeral task workspace of an experiment agent.
//!
//! The workspace holds only the approved `edit_paths`, materialised as plain
//! files from the pinned blobs of the approved Git baseline. There is no
//! `.git`, no checkout content and no other path to find. The initial variant
//! patch is applied by parsing the diff here; nothing else runs. After the
//! parent runs a shell between calls the tree is hostile: symlinks, hard
//! links, traversal, hooks and filters may have appeared. Every read and write
//! therefore walks the tree with `O_NOFOLLOW`, replaces leaves atomically and
//! re-checks the root on each call. Output is bounded and text only. The
//! scratch directory lives under the scratch root, is private (0700/0600) and
//! is removed on drop.

use super::*;
use rustix::fs::{self as at, AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// One file may not exceed this size, read or written.
const FILE_LIMIT: u64 = 2 * 1024 * 1024;
/// The initial patch handed to `open` may not exceed this size.
const PATCH_LIMIT: usize = 8 * 1024 * 1024;
/// The exported patch may not exceed this size.
const EXPORT_LIMIT: usize = 512 * 1024;
/// The approved contract may not name more paths than this.
const MAX_EDIT_PATHS: usize = 256;
/// Unchanged lines shown around every exported hunk.
const CONTEXT: usize = 3;
/// Cells of the dynamic programming table used to export a change.
const DP_LIMIT: u64 = 16_000_000;
/// Exact git marker for a final line without a newline.
const NO_NEWLINE: &str = "\\ No newline at end of file";

type Result<T> = std::result::Result<T, String>;

fn io_error(context: &str, err: Errno) -> String {
    format!("{context}: {err}")
}

fn hex_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Strict relative path: plain names only, no traversal, no `.git`, nothing a
/// shell, Git or the kernel could reinterpret.
fn validate_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains(['\\', '\0', '\r', '\n'])
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return Err("Invalid path.".into());
    }
    Ok(())
}

/// Plain text content: lines without their terminators, plus whether the last
/// line ends with a newline. An empty file has no lines.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileText {
    lines: Vec<String>,
    newline: bool,
}

impl FileText {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(bytes).map_err(|_| "Content is not text.".to_string())?;
        if text.is_empty() {
            return Ok(FileText {
                lines: vec![],
                newline: false,
            });
        }
        if let Some(body) = text.strip_suffix('\n') {
            return Ok(FileText {
                lines: body.split('\n').map(str::to_string).collect(),
                newline: true,
            });
        }
        Ok(FileText {
            lines: text.split('\n').map(str::to_string).collect(),
            newline: false,
        })
    }

    fn to_bytes(&self) -> Result<Vec<u8>> {
        if self.lines.is_empty() {
            return Ok(vec![]);
        }
        let mut bytes = self.lines.join("\n").into_bytes();
        if self.newline {
            bytes.push(b'\n');
        }
        if bytes.len() as u64 > FILE_LIMIT {
            return Err("File exceeds the limit.".into());
        }
        Ok(bytes)
    }
}

/// One line of a parsed hunk. `no_newline` records the `\` marker that git
/// prints after a line whose side does not end with a newline.
#[derive(Clone)]
struct Piece {
    kind: u8,
    text: String,
    no_newline: bool,
}

#[derive(Default)]
struct Hunk {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
    pieces: Vec<Piece>,
}

struct PatchedFile {
    path: String,
    hunks: Vec<Hunk>,
}

pub(super) struct Workspace {
    root: PathBuf,
    edit_paths: Vec<String>,
    /// Pinned baseline bytes per approved path. A path missing from the
    /// baseline has no entry. The disk state is never trusted as the
    /// baseline; the memory copy is the pinned reference.
    baseline: BTreeMap<String, Vec<u8>>,
}

impl Workspace {
    pub(super) fn open(
        c: &Controller,
        project: &str,
        contract: &Value,
        patch: &str,
    ) -> Result<Self> {
        if patch.len() > PATCH_LIMIT {
            return Err("Initial patch too large.".into());
        }
        let project = c.board.project(project).map_err(|e| e.to_string())?;
        let directory = project
            .directory
            .as_deref()
            .filter(|dir| !dir.trim().is_empty())
            .ok_or("The project has no enrolled directory.")?
            .to_string();
        let baseline = field(contract, "baseline")?;
        if !hex_oid(baseline) {
            return Err("Invalid baseline.".into());
        }
        let named = contract["edit_paths"]
            .as_array()
            .filter(|paths| !paths.is_empty() && paths.len() <= MAX_EDIT_PATHS)
            .ok_or("Invalid edit paths.")?;
        let mut edit_paths: Vec<String> = Vec::with_capacity(named.len());
        for value in named {
            let path = value.as_str().ok_or("Invalid edit path.")?;
            validate_path(path)?;
            if edit_paths.iter().any(|known| known == path) {
                return Err("Duplicate edit path.".into());
            }
            edit_paths.push(path.to_string());
        }

        // The private copy lives in the controller state, outside the root of
        // the local worker: the shell must not write beside its states.
        let scratch = c.dir.join("experiments/agent-workspaces");
        crate::experiments::private::owned_dir(&scratch)?;
        let root = scratch.join(format!("agent-workspace-{}", uuid::Uuid::new_v4()));
        crate::experiments::private::dir_all(&root).map_err(|e| e.to_string())?;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        let mut workspace = Workspace {
            root,
            edit_paths,
            baseline: BTreeMap::new(),
        };

        // Materialise the pinned blobs: read each bare blob by object id and
        // write it as a private plain file. A path missing from the baseline
        // stays absent; the initial patch or a later write may create it.
        for path in workspace.edit_paths.clone() {
            let Some(bytes) = read_pinned_blob(&directory, baseline, &path)? else {
                continue;
            };
            if bytes.len() as u64 > FILE_LIMIT {
                return Err(format!("{path} exceeds the file limit."));
            }
            FileText::parse(&bytes)?;
            write_materialised(&workspace.root, &path, &bytes)?;
            workspace.baseline.insert(path, bytes);
        }

        // Apply the approved initial variant patch by parsing it here only.
        for file in parse_patch(patch, &workspace.edit_paths)? {
            let old = workspace
                .baseline
                .get(&file.path)
                .map(|bytes| FileText::parse(bytes))
                .transpose()?
                .unwrap_or(FileText {
                    lines: vec![],
                    newline: false,
                });
            let applied = apply_file(&old, &file.hunks)?;
            let bytes = applied.to_bytes()?;
            write_materialised(&workspace.root, &file.path, &bytes)?;
        }
        Ok(workspace)
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn read(&self, path: &str) -> Result<String> {
        self.approved(path)?;
        validate_path(path)?;
        match read_materialised(&self.root, path)? {
            Some(bytes) => String::from_utf8(bytes).map_err(|_| "File is not text.".to_string()),
            None => Err("File is missing.".into()),
        }
    }

    pub(super) fn write(&self, path: &str, body: &str) -> Result<()> {
        self.approved(path)?;
        validate_path(path)?;
        if body.len() > FILE_LIMIT as usize {
            return Err("File exceeds the limit.".into());
        }
        write_materialised(&self.root, path, body.as_bytes())
    }

    /// The changed unified patch against the pinned baseline, in the strict
    /// `a/`/`b/` form the experiment verifier already checks. Unchanged and
    /// untouched paths contribute nothing.
    pub(super) fn patch(&self) -> Result<String> {
        let mut out = String::new();
        for path in &self.edit_paths {
            let current = read_materialised(&self.root, path)?;
            let pinned = match &self.baseline.get(path) {
                Some(bytes) => Some(FileText::parse(bytes)?),
                None => None,
            };
            let Some(current) = current else {
                // A path neither in the baseline nor on disk contributes
                // nothing. A baseline file that vanished is tampering.
                if pinned.is_some() {
                    return Err(format!("{path} is missing."));
                }
                continue;
            };
            let current = FileText::parse(&current)?;
            let hunks = pinned_hunks(pinned.as_ref(), &current)?;
            if !hunks.is_empty() {
                append_section(&mut out, path, &hunks)?;
            }
        }
        if out.len() > EXPORT_LIMIT {
            return Err("Exported patch too large.".into());
        }
        Ok(out)
    }

    fn approved(&self, path: &str) -> Result<()> {
        if !self.edit_paths.iter().any(|known| known == path) {
            return Err("Path is outside approved edit paths.".into());
        }
        Ok(())
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Run one fixed Git plumbing command in the project checkout. Only tree
/// lookups and bare blob reads ever run; input never reaches a shell, a hook,
/// a filter or a credential helper. The environment cannot carry controller
/// variables into Git.
fn git_bounded(directory: &str, args: &[&str], limit: u64) -> Result<Vec<u8>> {
    #[cfg(test)]
    crate::experiments::hooks::on_git();
    let mut command = crate::execution::controller_git();
    command
        .args(args)
        .current_dir(directory)
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    let output = crate::experiments::process::bounded_output(
        command,
        limit,
        crate::forge_cli::call_timeout(),
    )
    .map_err(|e| format!("Git did not run: {e}"))?;
    if output.stdout.len() as u64 > limit {
        return Err("Baseline content exceeds the file limit.".into());
    }
    if !output.status.success() {
        return Err(
            "Git baseline read failed. Ensure all approved objects are present locally.".into(),
        );
    }
    Ok(output.stdout)
}

/// Resolve one edit path at the baseline and read its bare blob by object id.
/// `None` means the path does not exist at the baseline yet.
pub(in crate::experiments) fn read_pinned_blob(
    directory: &str,
    baseline: &str,
    path: &str,
) -> Result<Option<Vec<u8>>> {
    validate_path(path)?;
    let tree = git_bounded(
        directory,
        &["ls-tree", "-z", baseline, "--", path],
        FILE_LIMIT,
    )?;
    let Some(record) = tree
        .split(|byte| *byte == 0)
        .find(|record| !record.is_empty())
    else {
        return Ok(None);
    };
    let record = std::str::from_utf8(record).map_err(|_| "Baseline entry is not text.")?;
    // The record is "<mode> <type> <oid>\t<path>"; the path is ignored.
    let (head, _) = record
        .split_once('\t')
        .ok_or("Baseline entry is malformed.")?;
    let mut fields = head.split(' ');
    let mode = fields.next().unwrap_or_default();
    let kind = fields.next().unwrap_or_default();
    let oid = fields.next().unwrap_or_default();
    if kind != "blob" || !matches!(mode, "100644" | "100755") {
        return Err(format!("{path} is not a regular file at the baseline."));
    }
    if !hex_oid(oid) {
        return Err("Baseline entry has no valid object id.".into());
    }
    let bytes = git_bounded(directory, &["cat-file", "blob", oid], FILE_LIMIT)?;
    Ok(Some(bytes))
}

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Walk the workspace root and the plain directory names leading to the leaf
/// without following a single symlink. The root is re-checked on every call:
/// after a shell ran, the directory may have been replaced or moved. With
/// `create`, missing directories are made private (0700). A symlink
/// component, a file where a directory must be, or traversal out of the tree
/// all fail.
fn open_parent(root: &Path, names: &[&str], create: bool) -> Result<OwnedFd> {
    let mut dir = at::openat(rustix::fs::CWD, "/", DIR_FLAGS, Mode::empty())
        .map_err(|e| io_error("The scratch root is not walkable", e))?;
    for name in root_components(root)? {
        dir = at::openat(&dir, name, DIR_FLAGS, Mode::empty())
            .map_err(|e| io_error("The workspace root is missing or was replaced", e))?;
    }
    for &name in &names[..names.len() - 1] {
        match at::openat(&dir, name, DIR_FLAGS, Mode::empty()) {
            Ok(fd) => dir = fd,
            Err(Errno::NOENT) if create => {
                at::mkdirat(&dir, name, Mode::from_raw_mode(0o700))
                    .map_err(|e| io_error("The workspace directory could not be made", e))?;
                dir = at::openat(&dir, name, DIR_FLAGS, Mode::empty())
                    .map_err(|e| io_error("The workspace directory is not a plain directory", e))?;
            }
            Err(Errno::NOENT) => return Err("The workspace path is missing.".into()),
            Err(Errno::LOOP) => return Err("The workspace path crosses a symlink.".into()),
            Err(err) => return Err(io_error("The workspace path is not walkable", err)),
        }
    }
    Ok(dir)
}

fn root_components(root: &Path) -> Result<Vec<&str>> {
    let text = root.to_str().ok_or("The workspace root is not text.")?;
    if !text.starts_with('/') {
        return Err("The workspace root is not absolute.".into());
    }
    Ok(text.split('/').filter(|part| !part.is_empty()).collect())
}

/// Read one materialised file. `Ok(None)` means the file is missing; every
/// other failure is hostile or over the limit.
fn read_materialised(root: &Path, path: &str) -> Result<Option<Vec<u8>>> {
    let names: Vec<&str> = path.split('/').collect();
    let parent = open_parent(root, &names, false)?;
    let leaf = names[names.len() - 1];
    let fd = match at::openat(
        &parent,
        leaf,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err("File is a symlink.".into()),
        Err(err) => return Err(io_error("The file could not be opened", err)),
    };
    let stat = at::fstat(&fd).map_err(|e| io_error("The file could not be inspected", e))?;
    if !FileType::from_raw_mode(stat.st_mode).is_file() {
        return Err("Path is not a regular file.".into());
    }
    if stat.st_nlink != 1 {
        return Err("File is hard linked.".into());
    }
    if (stat.st_size as u64) > FILE_LIMIT {
        return Err("File exceeds the limit.".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::from(fd)
        .take(FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("The file could not be read: {e}"))?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err("File exceeds the limit.".into());
    }
    Ok(Some(bytes))
}

/// Write one materialised file: a fresh private temp file, then an atomic
/// leaf replacement. A hostile symlink or hard link at the leaf can never
/// redirect the write, and the write never follows one.
fn write_materialised(root: &Path, path: &str, body: &[u8]) -> Result<()> {
    if body.len() as u64 > FILE_LIMIT {
        return Err("File exceeds the limit.".into());
    }
    let names: Vec<&str> = path.split('/').collect();
    let parent = open_parent(root, &names, true)?;
    let leaf = names[names.len() - 1];
    let mut temp = String::new();
    let mut fd = None;
    for _ in 0..3 {
        temp = format!(".entropy-agent-{}", Uuid::new_v4());
        match at::openat(
            &parent,
            &temp,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        ) {
            Ok(opened) => {
                fd = Some(opened);
                break;
            }
            Err(Errno::EXIST) => continue,
            Err(err) => return Err(io_error("The temporary file could not be made", err)),
        }
    }
    let Some(fd) = fd else {
        return Err("The temporary file name is taken.".into());
    };
    let written = std::fs::File::from(fd).write_all(body);
    let result = match written {
        Ok(()) => at::renameat(&parent, &temp, &parent, leaf)
            .map_err(|e| io_error("The file could not be replaced", e)),
        Err(e) => Err(format!("The file could not be written: {e}")),
    };
    if result.is_err() {
        let _ = at::unlinkat(&parent, &temp, AtFlags::empty());
    }
    result
}

/// Harmless Git metadata that may surround file sections. Anything else that
/// is not a header, a hunk or a body line is rejected.
fn is_metadata(line: &str) -> bool {
    line.starts_with("diff --git ")
        || line.starts_with("index ")
        || line.starts_with("new file mode ")
        || line.starts_with("deleted file mode ")
}

fn parse_range(text: &str) -> Result<(usize, usize, &str)> {
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == ','))
        .unwrap_or(text.len());
    let fields = &text[..split];
    let mut parts = fields.split(',');
    let start: usize = parts
        .next()
        .unwrap_or_default()
        .parse()
        .map_err(|_| "Invalid hunk header.".to_string())?;
    let count_text = parts.next().unwrap_or_default();
    if parts.next().is_some() {
        return Err("Invalid hunk header.".into());
    }
    let count: usize = if count_text.is_empty() {
        1
    } else {
        count_text
            .parse()
            .map_err(|_| "Invalid hunk header.".to_string())?
    };
    if (count == 0) != (start == 0) {
        return Err("Invalid hunk header.".into());
    }
    Ok((start, count, &text[split..]))
}

fn parse_hunk_header(line: &str) -> Result<Option<Hunk>> {
    let Some(rest) = line.strip_prefix("@@ -") else {
        return Ok(None);
    };
    let (old_start, old_count, rest) = parse_range(rest)?;
    let Some(rest) = rest.strip_prefix(" +") else {
        return Err("Invalid hunk header.".into());
    };
    let (new_start, new_count, rest) = parse_range(rest)?;
    if !rest.starts_with(" @@") {
        return Err("Invalid hunk header.".into());
    }
    if old_count == 0 && new_count == 0 {
        return Err("Empty hunk.".into());
    }
    Ok(Some(Hunk {
        old_start,
        old_count,
        new_start,
        new_count,
        pieces: vec![],
    }))
}

/// Parse the `@@` line and its body. `i` points at the first body line. The
/// body ends when both line quotas are met; one trailing newline marker may
/// still follow. Section markers inside an unfinished hunk are an error, with
/// one exception: a `--- ` header whose next line is `+++ ` belongs to the
/// next file section, because a deletion of a line starting with `-- ` is
/// indistinguishable from it otherwise.
fn parse_hunk_body(mut hunk: Hunk, lines: &[&str], mut i: usize) -> Result<(Hunk, usize)> {
    let mut old_seen = 0;
    let mut new_seen = 0;
    while old_seen < hunk.old_count || new_seen < hunk.new_count {
        let Some(line) = lines.get(i).copied() else {
            return Err("Patch ends inside a hunk.".into());
        };
        if line.starts_with("@@ ")
            || is_metadata(line)
            || (line.starts_with("--- ")
                && lines
                    .get(i + 1)
                    .and_then(|next| next.strip_prefix("+++ b/"))
                    .is_some_and(|path| !path.is_empty()))
        {
            return Err("Patch ends inside a hunk.".into());
        }
        i += 1;
        let text = line.get(1..).unwrap_or_default().to_string();
        match line.as_bytes().first() {
            Some(b' ') => {
                old_seen += 1;
                new_seen += 1;
                hunk.pieces.push(Piece {
                    kind: b' ',
                    text,
                    no_newline: false,
                });
            }
            Some(b'-') => {
                old_seen += 1;
                hunk.pieces.push(Piece {
                    kind: b'-',
                    text,
                    no_newline: false,
                });
            }
            Some(b'+') => {
                new_seen += 1;
                hunk.pieces.push(Piece {
                    kind: b'+',
                    text,
                    no_newline: false,
                });
            }
            Some(b'\\') => {
                if line != NO_NEWLINE {
                    return Err("Invalid newline marker.".into());
                }
                let last = hunk
                    .pieces
                    .last_mut()
                    .ok_or("Newline marker without a line.")?;
                if last.no_newline {
                    return Err("Double newline marker.".into());
                }
                last.no_newline = true;
            }
            _ => return Err("Unsupported patch line.".into()),
        }
    }
    if lines.get(i).copied() == Some(NO_NEWLINE) {
        let last = hunk
            .pieces
            .last_mut()
            .ok_or("Newline marker without a line.")?;
        if last.no_newline {
            return Err("Double newline marker.".into());
        }
        last.no_newline = true;
        i += 1;
    }
    Ok((hunk, i))
}

/// Strict positions of a file's hunks: no overlap, and every hunk starts
/// exactly where the previous one plus the unchanged lines between them end.
fn check_hunk_sequence(hunks: &[Hunk]) -> Result<()> {
    let mut old_end: Option<usize> = None;
    let mut new_end: Option<usize> = None;
    for hunk in hunks {
        let old_begin = if hunk.old_count > 0 {
            hunk.old_start - 1
        } else {
            hunk.old_start
        };
        let new_begin = if hunk.new_count > 0 {
            hunk.new_start - 1
        } else {
            hunk.new_start
        };
        let old_stop = old_begin + hunk.old_count;
        let new_stop = new_begin + hunk.new_count;
        if let (Some(prev_old), Some(prev_new)) = (old_end, new_end) {
            let gap = old_begin
                .checked_sub(prev_old)
                .ok_or("Overlapping hunks.")?;
            if new_begin != prev_new + gap {
                return Err("Inconsistent hunk positions.".into());
            }
        }
        old_end = Some(old_stop);
        new_end = Some(new_stop);
    }
    Ok(())
}

/// Compare the sealed Git commit, not the review's potentially truncated or
/// differently formatted diff. Never execute the candidate or checkout files.
pub(in crate::experiments) fn verify_tree(
    directory: &str,
    baseline: &str,
    candidate: &str,
    patch: &str,
    paths: &[String],
) -> Result<()> {
    if !hex_oid(baseline) || !hex_oid(candidate) || patch.len() > PATCH_LIMIT {
        return Err("Invalid experiment verification input.".into());
    }
    let parents = git_bounded(
        directory,
        &["rev-list", "--parents", "-1", candidate, "--"],
        512,
    )?;
    if parents != format!("{candidate} {baseline}\n").as_bytes() {
        return Err("Candidate is not a direct child of the tested baseline.".into());
    }
    let mut files = BTreeMap::new();
    for file in parse_patch(patch, paths)? {
        if files.insert(file.path, file.hunks).is_some() {
            return Err("Duplicate patch path.".into());
        }
    }
    if files.is_empty() || files.len() > MAX_EDIT_PATHS {
        return Err("Invalid winner file count.".into());
    }
    let raw = git_bounded(
        directory,
        &[
            "diff-tree",
            "-r",
            "--no-renames",
            "--no-abbrev",
            "--no-ext-diff",
            "--raw",
            "-z",
            baseline,
            candidate,
            "--",
        ],
        FILE_LIMIT,
    )?;
    let mut fields = std::str::from_utf8(&raw)
        .map_err(|_| "Invalid Git tree.")?
        .split_terminator('\0');
    while let Some(header) = fields.next() {
        let path = fields.next().ok_or("Missing candidate path.")?;
        let hunks = files
            .remove(path)
            .ok_or("Candidate includes an untested change.")?;
        let parts = header.split_ascii_whitespace().collect::<Vec<_>>();
        if parts.len() != 5
            || parts[4] != "M"
            || !matches!(parts[1], "100644" | "100755")
            || parts[0].strip_prefix(':') != Some(parts[1])
            || !hex_oid(parts[2])
            || !hex_oid(parts[3])
        {
            return Err("Winner must modify regular files without mode changes.".into());
        }
        let blob = |oid: &str| git_bounded(directory, &["cat-file", "blob", oid], FILE_LIMIT);
        let expected = apply_file(&FileText::parse(&blob(parts[2])?)?, &hunks)?.to_bytes()?;
        if expected != blob(parts[3])? {
            return Err("Candidate bytes differ from the tested winner.".into());
        }
    }
    if !files.is_empty() {
        return Err("Candidate omitted a tested file.".into());
    }
    Ok(())
}

/// A patch that only changes existing files, in the form that publication
/// verifies. Without approved paths (before the contract) each path of the
/// patch counts as approved.
pub(in crate::experiments) fn check_patch(patch: &str, approved: Option<&[String]>) -> Result<()> {
    let named: Vec<String> = patch
        .lines()
        .filter_map(|line| line.strip_prefix("--- a/").map(str::to_owned))
        .collect();
    let files = parse_patch(patch, approved.unwrap_or(&named))?;
    if files.is_empty() {
        return Err("Expected a unified patch.".into());
    }
    // A section header alone can create a file, so each one must belong to a
    // parsed file and cannot add or delete.
    for line in patch.lines() {
        if let Some(paths) = line.strip_prefix("diff --git ") {
            if !files
                .iter()
                .any(|file| paths == format!("a/{0} b/{0}", file.path))
            {
                return Err("Unsupported patch section.".into());
            }
        }
        if line.starts_with("new file mode ") || line.starts_with("deleted file mode ") {
            return Err("A patch cannot create or delete a file.".into());
        }
    }
    Ok(())
}

fn parse_patch(patch: &str, edit_paths: &[String]) -> Result<Vec<PatchedFile>> {
    let text = patch.strip_suffix('\n').unwrap_or(patch);
    if text.is_empty() {
        return Ok(vec![]);
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut i = 0;
    let mut files: Vec<PatchedFile> = vec![];
    while i < lines.len() {
        let line = lines[i];
        if is_metadata(line) {
            i += 1;
            continue;
        }
        let Some(old) = line.strip_prefix("--- a/").filter(|path| !path.is_empty()) else {
            return Err("Unsupported patch line.".into());
        };
        validate_path(old)?;
        if !edit_paths.iter().any(|path| path == old) {
            return Err("Patch path outside approved edit paths.".into());
        }
        i += 1;
        let Some(new) = lines
            .get(i)
            .and_then(|line| line.strip_prefix("+++ b/"))
            .filter(|path| !path.is_empty())
        else {
            return Err("Unsupported patch path.".into());
        };
        if new != old {
            return Err("Patch paths differ.".into());
        }
        i += 1;
        let mut hunks: Vec<Hunk> = vec![];
        while i < lines.len() {
            let line = lines[i];
            if is_metadata(line) {
                i += 1;
                continue;
            }
            if line.starts_with("--- ") {
                break;
            }
            let Some(hunk) = parse_hunk_header(line)? else {
                return Err("Unsupported patch line.".into());
            };
            let (hunk, next) = parse_hunk_body(hunk, &lines, i + 1)?;
            i = next;
            hunks.push(hunk);
        }
        if hunks.is_empty() {
            return Err("Patch file has no hunks.".into());
        }
        check_hunk_sequence(&hunks)?;
        files.push(PatchedFile {
            path: old.to_string(),
            hunks,
        });
    }
    Ok(files)
}

/// Apply a file's hunks strictly: context and deletions must match the pinned
/// text exactly, line quotas must hold, and a final old line without a
/// newline must carry its marker. Nothing is fuzzy. Unchanged lines between
/// and around hunks are carried over untouched.
fn apply_file(old: &FileText, hunks: &[Hunk]) -> Result<FileText> {
    let mut result = FileText {
        lines: vec![],
        newline: old.newline,
    };
    let mut pos = 0;
    let mut previous_stop = 0;
    let mut last_piece: Option<&Piece> = None;
    for (index, hunk) in hunks.iter().enumerate() {
        let start = if hunk.old_count > 0 {
            hunk.old_start - 1
        } else {
            hunk.old_start
        };
        let stop = start + hunk.old_count;
        if stop > old.lines.len() {
            return Err("Hunk does not fit the file.".into());
        }
        if index > 0 && start < previous_stop {
            return Err("Overlapping hunks.".into());
        }
        for line in &old.lines[pos..start] {
            result.lines.push(line.clone());
        }
        let mut cursor = start;
        for piece in &hunk.pieces {
            match piece.kind {
                b' ' | b'-' => {
                    if old.lines.get(cursor) != Some(&piece.text) {
                        return Err("Context does not match.".into());
                    }
                    if piece.no_newline && (cursor + 1 != old.lines.len() || old.newline) {
                        return Err("Newline marker mismatch.".into());
                    }
                    if piece.kind == b' ' {
                        result.lines.push(piece.text.clone());
                        last_piece = Some(piece);
                    }
                    cursor += 1;
                    if cursor == old.lines.len()
                        && !old.lines.is_empty()
                        && !old.newline
                        && !piece.no_newline
                    {
                        return Err("Missing newline marker.".into());
                    }
                }
                b'+' => {
                    result.lines.push(piece.text.clone());
                    last_piece = Some(piece);
                }
                _ => return Err("Unsupported patch line.".into()),
            }
        }
        if cursor != stop {
            return Err("Hunk line count mismatch.".into());
        }
        pos = stop;
        previous_stop = stop;
    }
    let trailing = old.lines.len() - pos;
    for line in &old.lines[pos..] {
        result.lines.push(line.clone());
    }
    result.newline = if trailing > 0 {
        old.newline
    } else if let Some(last) = last_piece {
        !last.no_newline
    } else {
        // Only deletions remain; the result ends at an untouched earlier
        // line, which always ended with a newline unless it is empty.
        !result.lines.is_empty()
    };
    if result.lines.is_empty() {
        result.newline = false;
    }
    Ok(result)
}

/// One step of an edit script. `Keep` carries the aligned old and new line
/// indices; the other variants name the line they consume or produce.
enum Op {
    Keep(usize, usize),
    Drop(usize),
    Add(usize),
}

/// Minimal edit script: common prefix and suffix first, then an LCS dynamic
/// programming table over the remainder. Beyond the table limit the export
/// fails closed instead of guessing.
fn diff_ops(old: &[String], new: &[String]) -> Result<Vec<Op>> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let a = &old[prefix..old.len() - suffix];
    let b = &new[prefix..new.len() - suffix];
    let n = a.len();
    let m = b.len();
    if (n as u64 + 1) * (m as u64 + 1) > DP_LIMIT {
        return Err("Difference too large to export.".into());
    }
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * (m + 1) + j] = if a[i] == b[j] {
                table[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                table[(i + 1) * (m + 1) + j].max(table[i * (m + 1) + j + 1])
            };
        }
    }
    let mut ops: Vec<Op> = (0..prefix).map(|i| Op::Keep(i, i)).collect();
    // The middle indices are relative to the trimmed arrays; the exported
    // ops must name lines of the original files, so the prefix offset applies.
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push(Op::Keep(prefix + i, prefix + j));
            i += 1;
            j += 1;
        } else if table[(i + 1) * (m + 1) + j] >= table[i * (m + 1) + j + 1] {
            ops.push(Op::Drop(prefix + i));
            i += 1;
        } else {
            ops.push(Op::Add(prefix + j));
            j += 1;
        }
    }
    while i < n {
        ops.push(Op::Drop(prefix + i));
        i += 1;
    }
    while j < m {
        ops.push(Op::Add(prefix + j));
        j += 1;
    }
    ops.extend((0..suffix).map(|k| Op::Keep(old.len() - suffix + k, new.len() - suffix + k)));
    Ok(ops)
}

/// Fold an edit script into hunks with `CONTEXT` unchanged lines around every
/// change, merging changes separated by fewer than two context windows. The
/// newline marker is decided per op: only the true final line of a side, when
/// that side does not end with a newline, carries it.
fn hunks_between(old: &FileText, current: &FileText) -> Result<Vec<Hunk>> {
    // A final newline state change is only visible when the final line
    // itself differs, so the comparison marks that line with a sentinel.
    // This is exactly how Git turns the trailing newline change into a
    // `-`/`+` pair; the sentinel never reaches the exported text.
    let mut old_cmp: Vec<String> = old.lines.clone();
    let mut new_cmp: Vec<String> = current.lines.clone();
    if old.newline != current.newline && !old_cmp.is_empty() && !new_cmp.is_empty() {
        let last = old_cmp.len() - 1;
        old_cmp[last].push_str("\u{0}old");
        let new_last = new_cmp.len() - 1;
        new_cmp[new_last].push_str("\u{0}new");
    }
    let ops = diff_ops(&old_cmp, &new_cmp)?;
    // Maximal change runs, as inclusive op-index ranges.
    let mut runs: Vec<(usize, usize)> = vec![];
    let mut i = 0;
    while i < ops.len() {
        if matches!(ops[i], Op::Keep(..)) {
            i += 1;
            continue;
        }
        let start = i;
        while i < ops.len() && !matches!(ops[i], Op::Keep(..)) {
            i += 1;
        }
        runs.push((start, i - 1));
    }
    if runs.is_empty() {
        return Ok(vec![]);
    }
    // Group runs separated by fewer than 2 * CONTEXT unchanged ops.
    let mut groups: Vec<(usize, usize)> = vec![];
    let mut g = 0;
    while g < runs.len() {
        let mut last = g;
        while last + 1 < runs.len() && runs[last + 1].0 - runs[last].1 - 1 < 2 * CONTEXT {
            last += 1;
        }
        groups.push((g, last));
        g = last + 1;
    }
    let mut hunks: Vec<Hunk> = vec![];
    for (first, last) in groups {
        // Extend the group with up to CONTEXT unchanged ops on each side.
        let mut start = runs[first].0;
        let mut lead = 0;
        while lead < CONTEXT && start > 0 && matches!(ops[start - 1], Op::Keep(..)) {
            start -= 1;
            lead += 1;
        }
        let mut stop = runs[last].1;
        let mut trail = 0;
        while trail < CONTEXT && stop + 1 < ops.len() && matches!(ops[stop + 1], Op::Keep(..)) {
            stop += 1;
            trail += 1;
        }
        let window = &ops[start..=stop];
        let mut old_start = 0;
        let mut old_count = 0;
        let mut new_start = 0;
        let mut new_count = 0;
        let mut pieces: Vec<Piece> = vec![];
        for op in window {
            match op {
                Op::Keep(old_index, new_index) => {
                    if old_count == 0 {
                        old_start = old_index + 1;
                    }
                    if new_count == 0 {
                        new_start = new_index + 1;
                    }
                    old_count += 1;
                    new_count += 1;
                    pieces.push(Piece {
                        kind: b' ',
                        text: old.lines[*old_index].clone(),
                        no_newline: *old_index + 1 == old.lines.len() && !old.newline,
                    });
                }
                Op::Drop(index) => {
                    if old_count == 0 {
                        old_start = index + 1;
                    }
                    old_count += 1;
                    pieces.push(Piece {
                        kind: b'-',
                        text: old.lines[*index].clone(),
                        no_newline: *index + 1 == old.lines.len() && !old.newline,
                    });
                }
                Op::Add(index) => {
                    if new_count == 0 {
                        new_start = index + 1;
                    }
                    new_count += 1;
                    pieces.push(Piece {
                        kind: b'+',
                        text: current.lines[*index].clone(),
                        no_newline: *index + 1 == current.lines.len() && !current.newline,
                    });
                }
            }
        }
        hunks.push(Hunk {
            old_start,
            old_count,
            new_start,
            new_count,
            pieces,
        });
    }
    Ok(hunks)
}

fn new_file_hunk(current: &FileText) -> Hunk {
    Hunk {
        old_start: 0,
        old_count: 0,
        new_start: 1,
        new_count: current.lines.len(),
        pieces: current
            .lines
            .iter()
            .enumerate()
            .map(|(index, line)| Piece {
                kind: b'+',
                text: line.clone(),
                no_newline: index + 1 == current.lines.len() && !current.newline,
            })
            .collect(),
    }
}

/// One file section: a single `a/`/`b/` header pair followed by every hunk.
/// The verifier already rejects any other shape, so the export never emits
/// `/dev/null`, mode lines, renames or metadata.
/// The hunks turning the pinned baseline into the current state of one path.
/// An unchanged path, an untouched absent path and an empty new file all
/// export nothing; the strict format has no room for an empty new file.
fn pinned_hunks(old: Option<&FileText>, current: &FileText) -> Result<Vec<Hunk>> {
    match old {
        Some(old) => {
            if old == current {
                return Ok(vec![]);
            }
            if old.lines == current.lines {
                // Only the final newline state differs.
                let last = old.lines.len() - 1;
                return Ok(vec![Hunk {
                    old_start: old.lines.len(),
                    old_count: 1,
                    new_start: current.lines.len(),
                    new_count: 1,
                    pieces: vec![
                        Piece {
                            kind: b'-',
                            text: old.lines[last].clone(),
                            no_newline: !old.newline,
                        },
                        Piece {
                            kind: b'+',
                            text: current.lines[last].clone(),
                            no_newline: !current.newline,
                        },
                    ],
                }]);
            }
            hunks_between(old, current)
        }
        None if current.lines.is_empty() => Ok(vec![]),
        None => Ok(vec![new_file_hunk(current)]),
    }
}

fn append_section(out: &mut String, path: &str, hunks: &[Hunk]) -> Result<()> {
    if hunks.is_empty() {
        return Ok(());
    }
    fn range(start: usize, count: usize) -> String {
        if count == 1 {
            start.to_string()
        } else {
            format!("{start},{count}")
        }
    }
    out.push_str(&format!("--- a/{path}\n+++ b/{path}\n"));
    for hunk in hunks {
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            range(hunk.old_start, hunk.old_count),
            range(hunk.new_start, hunk.new_count)
        ));
        for piece in &hunk.pieces {
            let prefix = match piece.kind {
                b' ' => " ",
                b'-' => "-",
                b'+' => "+",
                _ => return Err("Unsupported patch line.".into()),
            };
            out.push_str(prefix);
            out.push_str(&piece.text);
            out.push('\n');
            if piece.no_newline {
                out.push_str(NO_NEWLINE);
                out.push('\n');
            }
        }
    }
    if out.len() > EXPORT_LIMIT {
        return Err("Exported patch too large.".into());
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn ft(items: &[&str], newline: bool) -> FileText {
        FileText {
            lines: items.iter().map(|line| (*line).to_string()).collect(),
            newline,
        }
    }

    fn content(text: &FileText) -> String {
        String::from_utf8(text.to_bytes().unwrap()).unwrap()
    }

    fn round_trip(old: &FileText, current: &FileText) -> String {
        let hunks = pinned_hunks(Some(old), current).unwrap();
        let mut out = String::new();
        if !hunks.is_empty() {
            append_section(&mut out, "f.rs", &hunks).unwrap();
        }
        let paths = vec!["f.rs".to_string()];
        let files = parse_patch(&out, &paths).unwrap();
        assert_eq!(files.len(), usize::from(!hunks.is_empty()));
        if let Some(file) = files.first() {
            let applied = apply_file(old, &file.hunks).unwrap();
            assert_eq!(&applied, current, "round trip changed the content");
        } else {
            assert_eq!(old, current, "an empty export must mean no change");
        }
        out
    }

    #[test]
    fn exported_patches_round_trip_through_the_strict_parser() {
        // Unchanged files export nothing.
        round_trip(&ft(&["a", "b"], true), &ft(&["a", "b"], true));
        // A change in the middle of a file.
        round_trip(
            &ft(&["a", "b", "c", "d", "e"], true),
            &ft(&["a", "b", "X", "d", "e"], true),
        );
        // Prepend and append.
        round_trip(&ft(&["a", "b"], true), &ft(&["x", "a", "b"], true));
        round_trip(&ft(&["a", "b"], true), &ft(&["a", "b", "z"], true));
        // Deletions, including emptying the whole file.
        round_trip(&ft(&["a", "b", "c", "d"], true), &ft(&["a", "c"], true));
        round_trip(&ft(&["a", "b"], true), &ft(&[], false));
        // Creation over an absent baseline.
        round_trip(&ft(&[], false), &ft(&["n", "w"], true));
        // Final newline state changing in both directions.
        round_trip(&ft(&["q", "w"], false), &ft(&["q", "w"], true));
        round_trip(&ft(&["q", "w"], true), &ft(&["q", "w"], false));
        // Changing the final line of a file without a trailing newline.
        round_trip(&ft(&["a", "b"], false), &ft(&["a", "B"], false));
        // Removing the final line of a file without a trailing newline.
        round_trip(&ft(&["a", "b"], false), &ft(&["a"], true));
        // A changed line before an unchanged final line without newline.
        round_trip(&ft(&["a", "b", "c"], false), &ft(&["a", "B", "c"], true));
        // An unchanged final line without newline kept as context.
        round_trip(&ft(&["a", "b"], false), &ft(&["a", "b", "c"], true));
        // A change in the middle of a file without a trailing newline.
        round_trip(
            &ft(&["a", "b", "c", "d"], false),
            &ft(&["a", "b", "X", "d"], false),
        );
        // Two far apart changes stay separate hunks.
        round_trip(
            &ft(
                &["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11"],
                true,
            ),
            &ft(
                &["X", "2", "3", "4", "5", "6", "7", "8", "9", "10", "Y"],
                true,
            ),
        );
        // Changes closer than two context windows merge into one hunk.
        round_trip(
            &ft(
                &[
                    "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13",
                ],
                true,
            ),
            &ft(
                &[
                    "X", "2", "3", "4", "5", "Y", "7", "8", "9", "10", "11", "12", "13",
                ],
                true,
            ),
        );
        // A replacement of a run of lines.
        round_trip(
            &ft(&["a", "b", "c", "d", "e", "f", "g"], true),
            &ft(&["a", "Z", "Y", "X", "e", "f", "g"], true),
        );
    }

    #[test]
    fn the_export_matches_the_shape_of_real_git_diffs() {
        // The exact shape git prints for these changes, verified against
        // git 2.56 on the host: header pairs, counts, and newline markers.
        let mut out = String::new();
        let hunks =
            hunks_between(&ft(&["a", "b", "c"], true), &ft(&["a", "B", "c"], true)).unwrap();
        assert_eq!(hunks.len(), 1);
        append_section(&mut out, "f.rs", &hunks).unwrap();
        assert_eq!(
            out,
            "--- a/f.rs\n+++ b/f.rs\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"
        );
        // A changed final line of a file without a trailing newline, where
        // the new file gains the trailing newline: git deletes and re-adds
        // the final line with the marker on the old side.
        let mut out = String::new();
        let hunks =
            hunks_between(&ft(&["a", "b", "c"], false), &ft(&["a", "B", "c"], true)).unwrap();
        append_section(&mut out, "f.rs", &hunks).unwrap();
        assert_eq!(
            out,
            "--- a/f.rs\n+++ b/f.rs\n@@ -1,3 +1,3 @@\n a\n-b\n-c\n\\ No newline at end of file\n+B\n+c\n"
        );
        // Appending to a file without a trailing newline: same treatment.
        let mut out = String::new();
        let hunks = hunks_between(&ft(&["a", "b"], false), &ft(&["a", "b", "c"], true)).unwrap();
        append_section(&mut out, "h.rs", &hunks).unwrap();
        assert_eq!(
            out,
            "--- a/h.rs\n+++ b/h.rs\n@@ -1,2 +1,3 @@\n a\n-b\n\\ No newline at end of file\n+b\n+c\n"
        );
        // A newline-only change is synthesized by pinned_hunks; through
        // hunks_between it comes out as the same verified shape.
        let mut out = String::new();
        let hunks = hunks_between(&ft(&["q", "w"], false), &ft(&["q", "w"], true)).unwrap();
        append_section(&mut out, "g.rs", &hunks).unwrap();
        assert_eq!(
            out,
            "--- a/g.rs\n+++ b/g.rs\n@@ -1,2 +1,2 @@\n q\n-w\n\\ No newline at end of file\n+w\n"
        );
        // An unchanged file exports no section at all.
        let mut out = String::new();
        append_section(&mut out, "i.rs", &[]).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn the_parser_rejects_unsafe_patches() {
        let paths = vec!["f.rs".to_string()];
        let good = "--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-a\n+b\n";
        assert!(parse_patch(good, &paths).is_ok());
        assert!(parse_patch("", &paths).is_ok());
        for bad in [
            // /dev/null is not part of the strict subset.
            "--- /dev/null\n+++ b/f.rs\n@@ -0,0 +1 @@\n+a\n",
            // The two sides must name the same approved path.
            "--- a/f.rs\n+++ b/other.rs\n@@ -1 +1 @@\n-a\n+b\n",
            "--- a/g.rs\n+++ b/g.rs\n@@ -1 +1 @@\n-a\n+b\n",
            // Counts must match the body.
            "--- a/f.rs\n+++ b/f.rs\n@@ -1,2 +1,1 @@\n-a\n+b\n",
            "--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-a\n",
            // A zero start requires a zero count.
            "--- a/f.rs\n+++ b/f.rs\n@@ -0 +1 @@\n-a\n+b\n",
            "--- a/f.rs\n+++ b/f.rs\n@@ -1 +0 @@\n-a\n",
            // Body lines must be diff lines.
            "--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\nx-a\n+b\n",
            // Headers must be complete and in order.
            "--- a/f.rs\n",
            "--- a/f.rs\n+++ b/f.rs\n",
            "--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-a\n+b\n@@ -1 +1 @@\n-x\n+y\n",
            // Renames and mode changes are not part of the subset.
            "rename old.rs\n--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-a\n+b\n",
            "old mode 100644\n--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-a\n+b\n",
            // A traversal path never reaches the workspace.
            "--- a/../f.rs\n+++ b/../f.rs\n@@ -1 +1 @@\n-a\n+b\n",
            // Git metadata is fine, arbitrary metadata is not.
            "unknown metadata\n--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-a\n+b\n",
        ] {
            assert!(parse_patch(bad, &paths).is_err(), "accepted: {bad:?}");
        }
        // Metadata that git really prints is tolerated.
        assert!(parse_patch(
            "diff --git a/f.rs b/f.rs\nindex 1234567..89abcde 100644\n--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-a\n+b\n",
            &paths
        )
        .is_ok());
    }

    #[test]
    fn the_applier_is_strict_about_newlines_and_context() {
        let paths = vec!["f.rs".to_string()];
        // Removing the final line of a file without a trailing newline
        // requires the marker; without it the patch is refused.
        let old = FileText::parse(b"a\nb").unwrap();
        let without =
            parse_patch("--- a/f.rs\n+++ b/f.rs\n@@ -1,2 +1 @@\n a\n-b\n", &paths).unwrap();
        assert!(apply_file(&old, &without[0].hunks).is_err());
        let with = parse_patch(
            "--- a/f.rs\n+++ b/f.rs\n@@ -1,2 +1 @@\n a\n-b\n\\ No newline at end of file\n",
            &paths,
        )
        .unwrap();
        let applied = apply_file(&old, &with[0].hunks).unwrap();
        assert_eq!(content(&applied), "a\n");
        // Context must match the pinned text exactly.
        let lying = parse_patch("--- a/f.rs\n+++ b/f.rs\n@@ -1 +1 @@\n-x\n+b\n", &paths).unwrap();
        assert!(apply_file(&old, &lying[0].hunks).is_err());
        // A hunk outside the file is refused.
        let outside = parse_patch("--- a/f.rs\n+++ b/f.rs\n@@ -9 +1 @@\n-b\n+c\n", &paths).unwrap();
        assert!(apply_file(&old, &outside[0].hunks).is_err());
        // An added final line without a newline keeps the marker semantics.
        let current = ft(&["a", "B"], false);
        let patch = round_trip(&old, &current);
        assert!(patch.contains(NO_NEWLINE));
        let files = parse_patch(&patch, &paths).unwrap();
        let applied = apply_file(&old, &files[0].hunks).unwrap();
        assert_eq!(&applied, &current);
    }

    fn scratch_workspace(name: &str, edit_paths: &[&str]) -> Workspace {
        let root = Controller::scratch(name);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut baseline = BTreeMap::new();
        for path in edit_paths {
            baseline.insert((*path).to_string(), b"base\n".to_vec());
        }
        Workspace {
            root,
            edit_paths: edit_paths.iter().map(|path| (*path).to_string()).collect(),
            baseline,
        }
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn hostile_trees_are_refused_and_writes_stay_inside() {
        let ws = scratch_workspace("ws-hostile", &["dir/f.rs", "other.rs"]);
        let root = ws.root().to_path_buf();
        ws.write("dir/f.rs", "base\n").unwrap();
        ws.write("other.rs", "base\n").unwrap();
        // The scratch is private.
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join("dir/f.rs")), 0o600);
        assert_eq!(ws.read("dir/f.rs").unwrap(), "base\n");
        // Only approved paths are reachable.
        assert!(ws.read("outside.rs").is_err());
        assert!(ws.write("outside.rs", "x").is_err());
        assert!(ws.read("../escape").is_err());
        assert!(ws.write("dir/../x", "x").is_err());
        assert!(ws.write("/abs/f.rs", "x").is_err());
        assert!(ws.write("dir/.git/config", "x").is_err());
        // A symlink leaf is refused for reading.
        std::fs::remove_file(root.join("other.rs")).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", root.join("other.rs")).unwrap();
        assert!(ws.read("other.rs").is_err());
        // A write replaces the symlink leaf and never follows it.
        ws.write("other.rs", "repaired\n").unwrap();
        assert!(std::fs::symlink_metadata(root.join("other.rs"))
            .unwrap()
            .is_file());
        assert_eq!(ws.read("other.rs").unwrap(), "repaired\n");
        // A hard linked leaf is refused.
        std::fs::remove_file(root.join("other.rs")).unwrap();
        let twin = root.join("hidden-twin");
        std::fs::write(&twin, "twin\n").unwrap();
        let linked = root.join("other.rs");
        let twin_arg = std::ffi::CString::new(twin.as_os_str().as_encoded_bytes()).unwrap();
        let linked_arg = std::ffi::CString::new(linked.as_os_str().as_encoded_bytes()).unwrap();
        let status = unsafe {
            libc::link(
                twin_arg.as_bytes().as_ptr() as *const libc::c_char,
                linked_arg.as_bytes().as_ptr() as *const libc::c_char,
            )
        };
        assert_eq!(status, 0, "the fixture hard link failed");
        assert!(ws.read("other.rs").is_err());
        ws.write("other.rs", "repaired\n").unwrap();
        assert_eq!(ws.read("other.rs").unwrap(), "repaired\n");
        // A symlinked directory component is refused in both directions.
        std::fs::remove_file(root.join("other.rs")).unwrap();
        std::fs::remove_dir_all(root.join("dir")).unwrap();
        std::os::unix::fs::symlink("/arboretum", root.join("dir")).unwrap();
        assert!(ws.read("dir/f.rs").is_err());
        assert!(ws.write("dir/f.rs", "x").is_err());
        drop(ws);
        assert!(!root.exists(), "the scratch must be removed on drop");
    }

    #[test]
    fn a_replaced_root_is_detected() {
        let ws = scratch_workspace("ws-replaced", &["f.rs"]);
        let root = ws.root().to_path_buf();
        ws.write("f.rs", "base\n").unwrap();
        let moved = root.with_file_name(format!("{}.moved", root.to_string_lossy()));
        std::fs::rename(&root, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &root).unwrap();
        assert!(ws.read("f.rs").is_err());
        assert!(ws.write("f.rs", "x").is_err());
        assert!(ws.patch().is_err());
        drop(ws);
        let _ = std::fs::remove_dir_all(&moved);
        let _ = std::fs::remove_file(&root);
    }

    #[test]
    fn patch_exports_only_approved_changes() {
        let ws = scratch_workspace("ws-export", &["f.rs", "gone.rs", "new.rs"]);
        let root = ws.root().to_path_buf();
        ws.write("f.rs", "base\n").unwrap();
        ws.write("gone.rs", "base\n").unwrap();
        ws.write("f.rs", "changed\n").unwrap();
        // A baseline file that vanished is tampering, not a deletion.
        std::fs::remove_file(root.join("gone.rs")).unwrap();
        assert!(ws.patch().is_err());
        ws.write("gone.rs", "base\n").unwrap();
        // A new approved file is part of the change.
        ws.write("new.rs", "fresh\n").unwrap();
        // An unrelated extra file is ignored.
        std::fs::write(root.join("extra.txt"), "junk\n").unwrap();
        let exported = ws.patch().unwrap();
        assert!(exported.contains("--- a/f.rs\n+++ b/f.rs\n"));
        assert!(!exported.contains("gone.rs"));
        assert!(exported.contains("--- a/new.rs\n+++ b/new.rs\n"));
        assert!(!exported.contains("extra.txt"));
        // Reapplying the export to the pinned baseline reproduces the disk.
        let files = parse_patch(&exported, &ws.edit_paths).unwrap();
        assert_eq!(files.len(), 2);
        for file in files {
            let old = match ws.baseline.get(&file.path) {
                Some(bytes) => FileText::parse(bytes).unwrap(),
                None => FileText {
                    lines: vec![],
                    newline: false,
                },
            };
            let applied = apply_file(&old, &file.hunks).unwrap();
            let expected = std::fs::read(root.join(&file.path)).unwrap();
            assert_eq!(applied.to_bytes().unwrap(), expected);
        }
        drop(ws);
        assert!(!root.exists());
    }

    #[test]
    fn limits_are_enforced() {
        let ws = scratch_workspace("ws-limits", &["big.rs"]);
        let body = "x".repeat(FILE_LIMIT as usize + 1);
        assert!(ws.write("big.rs", &body).is_err());
        ws.write("big.rs", "small\n").unwrap();
        drop(ws);
    }

    #[test]
    fn review_requires_the_tested_tree_and_no_extra_changes() {
        let repo = crate::fixture::DisposableRepo::new("winner-tree");
        let dir = repo.root.to_str().unwrap();
        let baseline = repo.head();
        let patch="--- a/app.rs\n+++ b/app.rs\n@@ -1 +1 @@\n-pub fn add(a: i32, b: i32) -> i32 { a + b }\n+tested\n";
        let paths = vec!["app.rs".to_string()];
        repo.write("app.rs", "tested\n");
        // DisposableRepo also has an unrelated dirty config.rs.
        repo.git_ok(&["commit", "-m", "candidate", "--", "app.rs"]);
        let candidate = repo.head();
        verify_tree(dir, &baseline, &candidate, patch, &paths).unwrap();
        assert!(verify_tree(
            dir,
            &baseline,
            &candidate,
            &patch.replace("+tested", "+different"),
            &paths
        )
        .is_err());
        repo.write("config.rs", "unapproved\n");
        repo.git_ok(&["commit", "--amend", "-am", "extra"]);
        assert!(verify_tree(dir, &baseline, &repo.head(), patch, &paths).is_err());
    }

    #[test]
    fn baseline_ignores_local_replacement_objects() {
        let repo = crate::fixture::DisposableRepo::new("ws-replacement");
        let head = repo.head();
        let path = repo.root.to_str().unwrap();
        let original = read_pinned_blob(path, &head, "app.rs").unwrap();
        repo.git_ok(&["replace", "HEAD:app.rs", "HEAD:config.rs"]);
        assert_eq!(read_pinned_blob(path, &head, "app.rs").unwrap(), original);
    }

    #[test]
    fn opens_from_the_approved_baseline_only() {
        let repo = crate::fixture::DisposableRepo::new("m63-workspace");
        let baseline = repo.head();
        let controller = Controller::open_fixture(&Controller::scratch("ws-open"), 1).unwrap();
        let project = controller.board.create_project("m63").unwrap();
        controller
            .board
            .set_project_location(&project.id, &repo.root.to_string_lossy(), None, None)
            .unwrap();
        let contract = json!({
            "baseline": baseline,
            "edit_paths": ["app.rs", "config.rs", "fresh.rs"],
        });
        let patch = concat!(
            "--- a/app.rs\n+++ b/app.rs\n@@ -1 +1 @@\n",
            "-pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
            "+pub fn add(a: i32, b: i32) -> i32 { a + b + 0 }\n",
            "--- a/fresh.rs\n+++ b/fresh.rs\n@@ -0,0 +1 @@\n+fresh content\n",
        );
        let ws = Workspace::open(&controller, &project.id, &contract, patch).unwrap();
        // A product install has no fixed scratch directory: the copy lives in
        // the controller state.
        assert!(
            ws.root().starts_with(&controller.dir),
            "{}",
            ws.root().display()
        );
        // The sandboxed shell cannot write where a worker keeps its states.
        let worker_root = crate::experiments::fleet::transport::controller_scratch(&controller.dir);
        assert!(
            !ws.root().starts_with(&worker_root),
            "{}",
            ws.root().display()
        );
        // The initial variant patch was applied safely.
        assert_eq!(
            ws.read("app.rs").unwrap(),
            "pub fn add(a: i32, b: i32) -> i32 { a + b + 0 }\n"
        );
        // config.rs is the committed baseline, not the dirty maintainer edit.
        assert_eq!(
            ws.read("config.rs").unwrap(),
            "pub const MODE: &str = \"base\";\n"
        );
        // A created file exists; nothing else from the checkout does.
        assert_eq!(ws.read("fresh.rs").unwrap(), "fresh content\n");
        assert!(!ws.root().join(".git").exists());
        assert!(!ws.root().join("parser.rs").exists());
        // The export shows the applied change and the creation, and nothing
        // else, against the pinned baseline.
        let exported = ws.patch().unwrap();
        assert!(exported.contains("--- a/app.rs\n+++ b/app.rs\n"));
        assert!(exported.contains("--- a/fresh.rs\n+++ b/fresh.rs\n"));
        assert!(!exported.contains("config.rs"));
        // A project without a directory is refused.
        let missing = controller.board.create_project("m63-missing").unwrap();
        assert!(Workspace::open(&controller, &missing.id, &contract, "").is_err());
        // A baseline that is not a commit in the project is refused.
        let bogus = json!({"baseline": "f".repeat(40), "edit_paths": ["app.rs"]});
        assert!(Workspace::open(&controller, &project.id, &bogus, "").is_err());
        // An invalid contract shape is refused.
        let empty = json!({"baseline": baseline, "edit_paths": []});
        assert!(Workspace::open(&controller, &project.id, &empty, "").is_err());
        // A patch outside the approved paths is refused.
        let outside = "--- a/parser.rs\n+++ b/parser.rs\n@@ -0,0 +1 @@\n+x\n";
        assert!(Workspace::open(&controller, &project.id, &contract, outside).is_err());
        // Garbage is refused.
        assert!(Workspace::open(&controller, &project.id, &contract, "garbage").is_err());
        let root = ws.root().to_path_buf();
        drop(ws);
        assert!(!root.exists());
    }
}
