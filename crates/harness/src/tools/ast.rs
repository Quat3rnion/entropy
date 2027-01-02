use super::*;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

const MAX_OUTPUT_BYTES: usize = 32_000;
const MAX_PREVIEW_ENTRIES: usize = 128;

#[derive(Clone, Hash, PartialEq, Eq)]
struct PreviewKey {
    root: PathBuf,
    card_id: String,
    owner: String,
    spec_hash: String,
}

struct PlannedFile {
    rel: String,
    before: String,
    after: String,
    base_revision: Revision,
}

fn preview_cache() -> &'static Mutex<HashMap<PreviewKey, String>> {
    static CACHE: OnceLock<Mutex<HashMap<PreviewKey, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn store_preview(key: PreviewKey, token: String) {
    let mut cache = preview_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX_PREVIEW_ENTRIES && !cache.contains_key(&key) {
        if let Some(evict) = cache.keys().next().cloned() {
            cache.remove(&evict);
        }
    }
    cache.insert(key, token);
}

fn lookup_preview(key: &PreviewKey) -> Option<String> {
    preview_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .cloned()
}

fn take_preview(key: &PreviewKey) -> Option<String> {
    preview_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(key)
}

fn cap_output(notice: &str, output: String) -> String {
    let suffix = "\n[truncated at 32000 bytes]";
    let total = notice.len() + output.len();
    if total > MAX_OUTPUT_BYTES {
        let budget = MAX_OUTPUT_BYTES.saturating_sub(notice.len() + suffix.len());
        let end = output.floor_char_boundary(budget);
        format!("{notice}{}{suffix}", &output[..end])
    } else {
        format!("{notice}{output}")
    }
}

fn is_zero_match_exit(status: &std::process::ExitStatus, stderr: &str) -> bool {
    status.code() == Some(1) && (stderr.trim().is_empty() || stderr.contains("No files found"))
}

fn is_ignored_entry(name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | "node_modules" | ".venv" | "__pycache__" | ".next"
    ) || name.ends_with(".db")
}

fn walk_allowed(
    canonical_root: &Path,
    dir: &Path,
    access: &crate::sandbox::WorkspaceAccess,
    write: bool,
    out: &mut Vec<String>,
    denied_any: &mut bool,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if is_ignored_entry(&name) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            walk_allowed(canonical_root, &path, access, write, out, denied_any);
        } else if kind.is_file() {
            let Ok(rel) = path.strip_prefix(canonical_root) else {
                continue;
            };
            let Some(rel_str) = rel.to_str() else {
                continue;
            };
            if !crate::policy::canonical_path(rel_str) {
                continue;
            }
            let permitted = if write {
                access.can_write(rel_str)
            } else {
                access.can_read(rel_str)
            };
            if permitted {
                out.push(path.to_string_lossy().to_string());
            } else {
                *denied_any = true;
            }
        }
    }
}

fn validate_paths(
    root: &Path,
    canonical_root: &Path,
    args: &Value,
    access: Option<&crate::sandbox::WorkspaceAccess>,
    write: bool,
) -> Result<Option<Vec<String>>, ToolError> {
    let raw_paths = match args.get("paths") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let array = value.as_array().ok_or_else(|| {
                ToolError::BadArguments("paths must be an array of strings".into())
            })?;
            if array.is_empty() {
                return Err(ToolError::BadArguments("paths cannot be empty".into()));
            }
            let mut entries = Vec::with_capacity(array.len());
            for item in array {
                let s = item.as_str().ok_or_else(|| {
                    ToolError::BadArguments("paths entries must be strings".into())
                })?;
                entries.push(s);
            }
            Some(entries)
        }
    };

    let mut out = Vec::new();
    let Some(raw_paths) = raw_paths else {
        if let Some(access) = access {
            let mut denied_any = false;
            walk_allowed(
                canonical_root,
                canonical_root,
                access,
                write,
                &mut out,
                &mut denied_any,
            );
            if out.is_empty() {
                return if denied_any {
                    Err(ToolError::Workspace(
                        "path is denied by the workspace policy".into(),
                    ))
                } else {
                    Ok(None)
                };
            }
            out.sort();
            out.dedup();
            return Ok(Some(out));
        }
        return Ok(Some(vec![canonical_root.to_string_lossy().to_string()]));
    };

    for raw in raw_paths {
        if raw == "." {
            if let Some(access) = access {
                let mut denied_any = false;
                walk_allowed(
                    canonical_root,
                    canonical_root,
                    access,
                    write,
                    &mut out,
                    &mut denied_any,
                );
                if out.is_empty() && denied_any {
                    return Err(ToolError::Workspace(
                        "path is denied by the workspace policy".into(),
                    ));
                }
            } else {
                out.push(canonical_root.to_string_lossy().to_string());
            }
            continue;
        }
        if !crate::policy::canonical_path(raw) {
            return Err(ToolError::BadArguments(format!(
                "path '{raw}' escapes the workspace"
            )));
        }
        let joined = canonical_root.join(raw);
        let resolved = joined.canonicalize().map_err(|err| {
            if !write && access.is_none_or(|policy| policy.can_read(raw)) {
                read_error(raw, err)
            } else {
                ToolError::Io(format!("read {raw}: {err}"))
            }
        })?;
        if resolved != joined {
            return Err(ToolError::BadArguments(format!(
                "path '{raw}' escapes the workspace"
            )));
        }
        if resolved.is_file() {
            let file = workspace_path(root, raw, access, write)?;
            out.push(file.to_string_lossy().to_string());
        } else if resolved.is_dir() {
            if let Some(access) = access {
                let mut dir_files = Vec::new();
                let mut denied_any = false;
                walk_allowed(
                    canonical_root,
                    &resolved,
                    access,
                    write,
                    &mut dir_files,
                    &mut denied_any,
                );
                if dir_files.is_empty() && denied_any {
                    return Err(ToolError::Workspace(format!(
                        "path '{raw}' is denied by the workspace policy"
                    )));
                }
                out.extend(dir_files);
            } else {
                out.push(resolved.to_string_lossy().to_string());
            }
        } else {
            return Err(ToolError::BadArguments(format!(
                "path '{raw}' escapes the workspace"
            )));
        }
    }
    if out.is_empty() {
        return Ok(None);
    }
    out.sort();
    out.dedup();
    Ok(Some(out))
}

fn relative_match_path(raw: &str, root: &Path, canonical_root: &Path) -> Result<String, ToolError> {
    let path = Path::new(raw);
    let rel = if path.is_absolute() {
        path.strip_prefix(canonical_root)
            .or_else(|_| path.strip_prefix(root))
            .map_err(|_| ToolError::BadArguments(format!("path '{raw}' escapes the workspace")))?
    } else {
        path
    };
    let rel_str = rel
        .to_str()
        .ok_or_else(|| ToolError::BadArguments("matched path is not valid UTF-8".into()))?;
    if !crate::policy::canonical_path(rel_str) {
        return Err(ToolError::BadArguments(format!(
            "path '{rel_str}' escapes the workspace"
        )));
    }
    Ok(rel_str.to_string())
}

fn apply_byte_edits(
    before: &str,
    mut edits: Vec<(usize, usize, String)>,
) -> Result<String, ToolError> {
    edits.sort_by_key(|(start, end, _)| (*start, *end));
    let mut non_overlapping = Vec::with_capacity(edits.len());
    let mut last_end = 0usize;
    for (start, end, replacement) in edits {
        if start > end
            || end > before.len()
            || !before.is_char_boundary(start)
            || !before.is_char_boundary(end)
        {
            return Err(ToolError::Workspace(
                "ast-grep returned invalid byte offsets for rewrite".into(),
            ));
        }
        if start < last_end {
            continue;
        }
        last_end = end;
        non_overlapping.push((start, end, replacement));
    }
    let mut after = String::with_capacity(before.len());
    let mut cursor = 0usize;
    for (start, end, replacement) in non_overlapping {
        after.push_str(&before[cursor..start]);
        after.push_str(&replacement);
        cursor = end;
    }
    after.push_str(&before[cursor..]);
    Ok(after)
}

fn plan_rewrites(
    stdout: &[u8],
    root: &Path,
    canonical_root: &Path,
    access: Option<&crate::sandbox::WorkspaceAccess>,
    write: bool,
) -> Result<Vec<PlannedFile>, ToolError> {
    let trimmed = std::str::from_utf8(stdout)
        .map_err(|_| ToolError::Workspace("ast-grep returned non-UTF-8 JSON output".into()))?
        .trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let entries: Vec<Value> = serde_json::from_str(trimmed)
        .map_err(|e| ToolError::Workspace(format!("parse ast-grep rewrite JSON: {e}")))?;
    let mut by_file: BTreeMap<String, Vec<(usize, usize, String)>> = BTreeMap::new();
    for entry in entries {
        let Some(file_raw) = entry["file"].as_str() else {
            continue;
        };
        let Some(replacement) = entry["replacement"].as_str() else {
            continue;
        };
        let offsets = &entry["replacementOffsets"];
        let (Some(start), Some(end)) = (offsets["start"].as_u64(), offsets["end"].as_u64()) else {
            continue;
        };
        let rel = relative_match_path(file_raw, root, canonical_root)?;
        by_file.entry(rel).or_default().push((
            start as usize,
            end as usize,
            replacement.to_string(),
        ));
    }
    let mut planned = Vec::new();
    for (rel, edits) in by_file {
        let full = workspace_path(root, &rel, access, write)?;
        let bytes =
            std::fs::read(&full).map_err(|err| ToolError::Io(format!("read {rel}: {err}")))?;
        let base_revision = crate::types::revision_of(&bytes);
        let before = String::from_utf8(bytes)
            .map_err(|_| ToolError::Workspace(format!("file '{rel}' is not valid UTF-8")))?;
        let after = apply_byte_edits(&before, edits)?;
        if after != before {
            planned.push(PlannedFile {
                rel,
                before,
                after,
                base_revision,
            });
        }
    }
    Ok(planned)
}

fn spec_hash(pattern: &str, rewrite: &str, lang: &str, glob: &str, paths: &[String]) -> String {
    let payload = json!({
        "pattern": pattern,
        "rewrite": rewrite,
        "lang": lang,
        "glob": glob,
        "paths": paths,
    });
    crate::types::revision_of(payload.to_string().as_bytes())
}

fn preview_token(spec: &str, planned: &[PlannedFile]) -> String {
    let files: Vec<_> = planned
        .iter()
        .map(|file| json!([file.rel, file.base_revision]))
        .collect();
    let payload = json!({
        "v": 1,
        "spec": spec,
        "files": files,
    });
    crate::types::revision_of(payload.to_string().as_bytes())
}

pub(super) fn run_ast(
    sandbox: &Sandbox,
    root: &Path,
    args: Vec<&str>,
    checkpoint: Option<DeferredCheckpoint<'_>>,
) -> Result<crate::sandbox::WorkerOutput, ToolError> {
    // Check the worker's PATH, not the controller's. Pass all patterns and
    // paths as arguments; none become part of the script.
    let args: Vec<_> = ["-c", "exec ast-grep \"$@\"", "entropy-ast"]
        .into_iter()
        .chain(args)
        .collect();
    let sandbox = sandbox
        .prepare_command("/bin/sh", &args)
        .map_err(ToolError::Workspace)?;
    let worker = capture_tool(checkpoint, root, "ast", || {
        sandbox
            .output(root, "/bin/sh", args)
            .map_err(ToolError::Workspace)
    })?;
    if worker.output.status.code() == Some(127) {
        return Err(ToolError::Workspace(format!(
            "{}ast-grep is not installed or cannot be started in the worker",
            worker.notice()
        )));
    }
    Ok(worker)
}

/// Structural code search and rewrite via ast-grep. Search is read-only;
/// rewrite is two-phase (preview with a token, then apply via workspace
/// attribution) so a stale file cannot be rewritten blindly.
pub(super) fn call_ast(
    args: &Value,
    ctx: &ToolContext,
    sandbox: &Sandbox,
    checkpoint: Option<DeferredCheckpoint<'_>>,
    access: Option<&crate::sandbox::WorkspaceAccess>,
) -> Result<ToolResult, ToolError> {
    let action = string_arg(args, "action")?;
    let pattern = string_arg(args, "pattern")?;
    if pattern.trim().is_empty() {
        return Err(ToolError::BadArguments("pattern is required".to_string()));
    }
    let lang = args["lang"].as_str().unwrap_or("");
    let glob = args["glob"].as_str().unwrap_or("");
    let rewrite = args["rewrite"].as_str().unwrap_or("");
    let apply = action == "rewrite" && args["apply"].as_bool().unwrap_or(false);
    let canonical_root = ctx
        .root
        .canonicalize()
        .map_err(|err| ToolError::Io(err.to_string()))?;
    let paths = validate_paths(&ctx.root, &canonical_root, args, access, apply)?;

    match action {
        "search" => {
            let Some(paths) = paths else {
                return Ok(ToolResult {
                    output: format!("no structural matches for {pattern}"),
                    log_handle: None,
                    revision: None,
                });
            };
            let mut command = vec!["run", "-p", pattern];
            if !lang.is_empty() {
                command.extend(["-l", lang]);
            }
            if !glob.is_empty() {
                command.extend(["--globs", glob]);
            }
            command.push("--");
            command.extend(paths.iter().map(String::as_str));
            let worker = run_ast(sandbox, &ctx.root, command, None)?;
            let notice = worker.notice();
            let out = worker.output;
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() {
                if is_zero_match_exit(&out.status, &stderr) {
                    return Ok(ToolResult {
                        output: format!("{notice}no structural matches for {pattern}"),
                        log_handle: None,
                        revision: None,
                    });
                }
                let error: String = stderr.trim().chars().take(400).collect();
                let detail = if error.is_empty() {
                    format!("ast-grep exited with status {}", out.status)
                } else {
                    error
                };
                return Err(ToolError::Workspace(format!("{notice}{detail}")));
            }
            let output = String::from_utf8_lossy(&out.stdout).to_string();
            let output = if output.trim().is_empty() {
                let mut empty = format!("no structural matches for {pattern}");
                let warning: String = stderr.trim().chars().take(400).collect();
                if !warning.is_empty() {
                    empty = format!("{empty}\n{warning}");
                }
                cap_output(&notice, empty)
            } else {
                cap_output(&notice, output)
            };
            Ok(ToolResult {
                output,
                log_handle: None,
                revision: None,
            })
        }
        "rewrite" => {
            if rewrite.trim().is_empty() {
                return Err(ToolError::BadArguments(
                    "rewrite is required for the rewrite action".to_string(),
                ));
            }
            let (notice, planned, paths_for_spec) = match paths {
                None => (String::new(), Vec::new(), Vec::new()),
                Some(paths) => {
                    let mut command = vec!["run", "-p", pattern, "-r", rewrite];
                    if !lang.is_empty() {
                        command.extend(["-l", lang]);
                    }
                    if !glob.is_empty() {
                        command.extend(["--globs", glob]);
                    }
                    command.push("--json=compact");
                    command.push("--");
                    command.extend(paths.iter().map(String::as_str));
                    let worker = run_ast(sandbox, &ctx.root, command, None)?;
                    let notice = worker.notice().to_string();
                    let out = worker.output;
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    if !out.status.success() {
                        if is_zero_match_exit(&out.status, &stderr) {
                            (notice, Vec::new(), paths)
                        } else {
                            let error: String = stderr.trim().chars().take(400).collect();
                            let detail = if error.is_empty() {
                                format!("ast-grep exited with status {}", out.status)
                            } else {
                                error
                            };
                            return Err(ToolError::Workspace(format!("{notice}{detail}")));
                        }
                    } else {
                        let planned =
                            plan_rewrites(&out.stdout, &ctx.root, &canonical_root, access, apply)?;
                        (notice, planned, paths)
                    }
                }
            };
            let spec = spec_hash(pattern, rewrite, lang, glob, &paths_for_spec);
            let token = preview_token(&spec, &planned);
            let key = PreviewKey {
                root: canonical_root,
                card_id: ctx.card_id.clone(),
                owner: ctx.owner.clone(),
                spec_hash: spec,
            };

            if !apply {
                if planned.is_empty() {
                    return Ok(ToolResult {
                        output: format!("{notice}no matches for {pattern}"),
                        log_handle: None,
                        revision: None,
                    });
                }
                store_preview(key, token.clone());
                let mut diff = String::new();
                for file in &planned {
                    if !diff.is_empty() {
                        diff.push('\n');
                    }
                    diff.push_str(&format!(
                        "{}\n{}",
                        file.rel,
                        format_edit_diff(&file.before, &file.after)
                    ));
                }
                let output = cap_output(
                    &notice,
                    format!(
                        "Preview only. Review the diff, then call again with apply: true and preview_token: \"{token}\".\npreview_token: {token}\n{diff}"
                    ),
                );
                return Ok(ToolResult {
                    output,
                    log_handle: None,
                    revision: None,
                });
            }

            match args.get("preview_token") {
                Some(Value::String(requested)) => {
                    if requested.trim() != token {
                        return Err(ToolError::Workspace(
                            "ast rewrite refused: preview_token is stale or does not match current files; run preview again".into(),
                        ));
                    }
                }
                Some(Value::Null) | None => {
                    if let Some(expected) = lookup_preview(&key) {
                        if expected != token {
                            return Err(ToolError::Workspace(
                                "ast rewrite refused: files changed since preview; run preview again".into(),
                            ));
                        }
                    }
                }
                Some(_) => {
                    return Err(ToolError::BadArguments(
                        "preview_token must be a string".into(),
                    ));
                }
            }
            if planned.is_empty() {
                take_preview(&key);
                return Ok(ToolResult {
                    output: format!("{notice}rewrite applied; no matches remained"),
                    log_handle: None,
                    revision: None,
                });
            }
            // Validate existing claims before writing the first file so a
            // conflict on a later file does not leave a partial multi-file rewrite.
            for file in &planned {
                if let Some(claim) = ctx
                    .workspace
                    .claim_state(&file.rel)
                    .map_err(|e| ToolError::Workspace(e.to_string()))?
                {
                    if claim.owner != ctx.owner {
                        return Err(ToolError::Workspace(format!(
                            "cannot rewrite '{}': claimed by {}",
                            file.rel, claim.owner
                        )));
                    }
                    if claim.base_revision != file.base_revision {
                        return Err(ToolError::Workspace(format!(
                            "cannot rewrite '{}': file changed from claim base",
                            file.rel
                        )));
                    }
                }
            }
            take_preview(&key);
            capture_tool(checkpoint, &ctx.root, "ast", || {
                for file in &planned {
                    ctx.workspace
                        .edit_from(
                            &ctx.card_id,
                            &file.rel,
                            &ctx.owner,
                            &file.after,
                            Some(&file.base_revision),
                        )
                        .map_err(|e| ToolError::Workspace(e.to_string()))?;
                    let _ = ctx.workspace.rebase(&file.rel, &ctx.owner);
                }
                Ok(())
            })?;
            let mut diff = String::new();
            for file in &planned {
                if !diff.is_empty() {
                    diff.push('\n');
                }
                diff.push_str(&format!(
                    "{}\n{}",
                    file.rel,
                    format_edit_diff(&file.before, &file.after)
                ));
            }
            let count = planned.len();
            let suffix = if count == 1 { "" } else { "s" };
            let output = cap_output(
                &notice,
                format!("rewrite applied ({count} file{suffix}).\n{diff}"),
            );
            Ok(ToolResult {
                output,
                log_handle: None,
                revision: None,
            })
        }
        other => Err(ToolError::BadArguments(format!(
            "unknown ast action '{other}' (search or rewrite)"
        ))),
    }
}

pub(super) fn walk(root: &PathBuf) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if is_ignored_entry(&name) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                out.extend(walk(&path));
            } else if kind.is_file() {
                out.push(path);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn exit_status(code: i32) -> std::process::ExitStatus {
        Command::new("sh")
            .args(["-c", &format!("exit {code}")])
            .status()
            .unwrap()
    }

    #[test]
    fn is_zero_match_exit_requires_exit_code_one() {
        let exit_0 = exit_status(0);
        let exit_1 = exit_status(1);
        let exit_2 = exit_status(2);

        assert!(is_zero_match_exit(&exit_1, ""));
        assert!(is_zero_match_exit(&exit_1, "  \n"));
        assert!(is_zero_match_exit(&exit_1, "No files found"));
        assert!(!is_zero_match_exit(&exit_1, "parse error"));
        assert!(!is_zero_match_exit(&exit_2, "No files found"));
        assert!(!is_zero_match_exit(&exit_2, ""));
        assert!(!is_zero_match_exit(&exit_0, "No files found"));
    }

    #[test]
    fn walk_and_walk_allowed_skip_generated_dirs() {
        let repo = crate::fixture::DisposableRepo::new("ast-walk-ignores");
        for file in [
            "src/ok.rs",
            "node_modules/pkg/a.js",
            ".venv/lib/b.py",
            "__pycache__/c.txt",
            ".next/server/d.js",
        ] {
            let path = repo.root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x\n").unwrap();
        }

        let walked = walk(&repo.root);
        let walked_rels: Vec<String> = walked
            .iter()
            .map(|p| {
                p.strip_prefix(&repo.root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(
            walked_rels.iter().any(|p| p == "src/ok.rs"),
            "{walked_rels:?}"
        );
        for ignored in ["node_modules", ".venv", "__pycache__", ".next"] {
            assert!(
                !walked_rels.iter().any(|p| p.contains(ignored)),
                "walk should skip {ignored}: {walked_rels:?}"
            );
        }

        let mut settings = crate::sandbox::ProjectSettings::default();
        settings.sandbox.workspace = crate::sandbox::WorkspaceMode::Managed;
        settings.sandbox.workspace_rules.read = vec!["**".into()];
        let access = crate::sandbox::workspace_access(&settings, None)
            .unwrap()
            .unwrap();
        let canonical_root = repo.root.canonicalize().unwrap();
        let mut allowed = Vec::new();
        let mut denied_any = false;
        walk_allowed(
            &canonical_root,
            &canonical_root,
            &access,
            false,
            &mut allowed,
            &mut denied_any,
        );
        let allowed_rels: Vec<String> = allowed
            .iter()
            .map(|p| {
                Path::new(p)
                    .strip_prefix(&canonical_root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(
            allowed_rels.iter().any(|p| p == "src/ok.rs"),
            "{allowed_rels:?}"
        );
        for ignored in ["node_modules", ".venv", "__pycache__", ".next"] {
            assert!(
                !allowed_rels.iter().any(|p| p.contains(ignored)),
                "walk_allowed should skip {ignored}: {allowed_rels:?}"
            );
        }
    }
}
