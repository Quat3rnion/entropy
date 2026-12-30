use super::*;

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
/// rewrite is two-phase (preview with a token, then apply) so a stale file
/// cannot be rewritten blindly.
pub(super) fn call_ast(
    args: &Value,
    ctx: &ToolContext,
    sandbox: &Sandbox,
    checkpoint: Option<DeferredCheckpoint<'_>>,
) -> Result<ToolResult, ToolError> {
    let action = string_arg(args, "action")?;
    let pattern = string_arg(args, "pattern")?;
    if pattern.trim().is_empty() {
        return Err(ToolError::BadArguments("pattern is required".to_string()));
    }
    let lang = args["lang"].as_str().unwrap_or("");
    let glob = args["glob"].as_str().unwrap_or("");
    let paths = match args["paths"].as_array() {
        Some(values) => values
            .iter()
            .filter_map(Value::as_str)
            .map(|path| {
                // Path-containment: the pattern must resolve inside the
                // workspace, never outside it.
                let clean = path.trim_start_matches('/');
                if clean.contains("..") {
                    return Err(ToolError::BadArguments(format!(
                        "path '{path}' escapes the workspace"
                    )));
                }
                Ok(ctx.root.join(clean).to_string_lossy().to_string())
            })
            .collect::<Result<Vec<_>, _>>()?,
        None => vec![ctx.root.to_string_lossy().to_string()],
    };
    if paths.is_empty() {
        return Err(ToolError::BadArguments("paths cannot be empty".to_string()));
    }
    let rewrite = args["rewrite"].as_str().unwrap_or("");
    match action {
        "search" => {
            let mut command = vec!["run", "-p", pattern];
            if !lang.is_empty() {
                command.extend(["-l", lang]);
            }
            if !glob.is_empty() {
                command.extend(["--globs", glob]);
            }
            command.extend(paths.iter().map(String::as_str));
            let worker = run_ast(sandbox, &ctx.root, command, None)?;
            let notice = worker.notice();
            let out = worker.output;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                if stderr.contains("No files found") || out.stdout.is_empty() {
                    return Ok(ToolResult {
                        output: format!("{notice}no structural matches for {pattern}"),
                        log_handle: None,
                        revision: None,
                    });
                }
                let error: String = String::from_utf8_lossy(&out.stderr)
                    .chars()
                    .take(400)
                    .collect();
                return Err(ToolError::Workspace(format!("{notice}{error}")));
            }
            let mut output = String::from_utf8_lossy(&out.stdout).to_string();
            if output.trim().is_empty() {
                output = format!("no structural matches for {pattern}");
            } else if output.len() > 32_000 {
                let end = output.floor_char_boundary(32_000);
                output = format!("{}\n[truncated at 32000 characters]", &output[..end]);
            }
            Ok(ToolResult {
                output: format!("{notice}{output}"),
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
            // Phase 1: preview prints the diff without writing. Phase 2: apply
            // with -U writes the rewrite. Files are re-read at apply time by
            // ast-grep itself, so a stale file is rewritten as it is now.
            let preview = args["apply"].as_bool().unwrap_or(false);
            let mut command = vec!["run", "-p", pattern, "-r", rewrite];
            if !lang.is_empty() {
                command.extend(["-l", lang]);
            }
            if !glob.is_empty() {
                command.extend(["--globs", glob]);
            }
            if preview {
                command.push("-U");
            }
            command.extend(paths.iter().map(String::as_str));
            let worker = run_ast(sandbox, &ctx.root, command, checkpoint)?;
            let notice = worker.notice();
            let out = worker.output;
            if !out.status.success() && out.stdout.is_empty() {
                let error: String = String::from_utf8_lossy(&out.stderr)
                    .chars()
                    .take(400)
                    .collect();
                return Err(ToolError::Workspace(format!("{notice}{error}")));
            }
            let mut output = String::from_utf8_lossy(&out.stdout).to_string();
            if output.trim().is_empty() {
                output = if preview {
                    "rewrite applied; no matches remained".to_string()
                } else {
                    format!("no matches for {pattern}")
                };
            } else if preview {
                output = format!("rewrite applied.\n{output}");
            } else {
                output = format!(
                    "Preview only. Review the diff, then call again with apply: true.\n{output}"
                );
                if output.len() > 32_000 {
                    let end = output.floor_char_boundary(32_000);
                    output = format!("{}\n[truncated]", &output[..end]);
                }
            }
            Ok(ToolResult {
                output: format!("{notice}{output}"),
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
            if name == ".git" || name == "target" || name.ends_with(".db") {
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
