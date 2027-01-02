use super::*;

pub(super) fn provider_context_refusal(error: &AgentError) -> bool {
    let AgentError::Tool(message) = error else {
        return false;
    };
    let message = message.to_ascii_lowercase();
    let after_prefix = message
        .strip_prefix("model request failed: http ")
        .or_else(|| {
            message
                .split_once(": model request failed: http ")
                .map(|(_, rest)| rest)
        });
    let Some((status, detail)) = after_prefix.and_then(|rest| rest.split_once(':')) else {
        return false;
    };
    matches!(status.trim(), "400" | "413" | "422")
        && [
            "context_length_exceeded",
            "maximum context length",
            "prompt is too long",
            "prompt too long",
            "prompt does not fit",
            "input is too long",
            "exceeds the maximum number of tokens",
            "too many tokens",
            "exceed_context_size_error",
        ]
        .iter()
        .any(|marker| detail.contains(marker))
}

/// Strict allowlist of pure read-only, idempotent tools that may execute
/// concurrently within one model turn. Workspace, board, memory, schedule,
/// subagent, plugin, shell, and network-mutation tools run serially so
/// EffectLedger, checkpoints, and ordering invariants hold.
pub(super) fn is_parallel_read_only_tool(name: &str, args: &Value) -> bool {
    crate::event_memory::is_tool(name)
        || matches!(
            name,
            "read"
                | "glob"
                | "grep"
                | "symbol_navigation"
                | "board_inspect"
                | "docs_list"
                | "docs_search"
                | "docs_read"
                | "skills_list"
                | "skill_view"
                | "handbook_search"
                | "repo_map"
                | "agents_list"
                | "agent_show"
                | "tool_catalog"
                | "settings_show"
                | "profiles_list"
                | "profile_show"
                | "permissions_show"
                | "usage_show"
                | "recipes_list"
                | "providers_list"
                | "card_transcript_read"
                | "memory_search"
        )
        || (name == "ast"
            && args["action"] == "search"
            && args.get("rewrite").is_none()
            && args["apply"] != true)
}

pub(super) fn is_inspection_call(call: &ToolCall) -> bool {
    matches!(call.name.as_str(), "read" | "grep" | "glob")
        || (call.name == "managed_shell"
            && call.arguments["command"].as_str().is_some_and(|cmd| {
                matches!(
                    cmd.split_whitespace().next(),
                    Some("sed" | "cat" | "head" | "grep" | "rg")
                )
            }))
}

pub(super) fn record_skill_view_use(
    upkeep_scope: Option<(
        crate::tools::InteractionContext<'_>,
        &crate::profiles::Profile,
    )>,
    attempt_id: &str,
    tool_name: &str,
    output: &str,
) {
    if tool_name != "skill_view" {
        return;
    }
    if let Some((scope, p)) = upkeep_scope {
        let data = serde_json::from_str::<Value>(output).unwrap_or_default();
        if let (Some(id), Some(version)) = (data["id"].as_str(), data["version"].as_str()) {
            scope
                .controller
                .record_skill_uses(p, attempt_id, &[(id.into(), version.into())]);
        }
    }
}

fn normalize_lexical_path(path: &str) -> String {
    use std::path::{Component, Path};
    let mut absolute = false;
    let mut parts: Vec<String> = Vec::new();
    for component in Path::new(path.trim()).components() {
        match component {
            Component::Prefix(prefix) => parts.push(prefix.as_os_str().to_string_lossy().into()),
            Component::RootDir => absolute = true,
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(last) if last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..".to_string());
                }
            }
            Component::Normal(part) => parts.push(part.to_string_lossy().into()),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// True when two calls in a batch touch the same file path and at least one
/// writes to the workspace (e.g. two edits to the same file, or an edit and a
/// read of the same file). Such batches must run serially to avoid base
/// revision races.
pub(super) fn parallel_path_conflict(calls: &[ToolCall], tools: &ToolRegistry) -> bool {
    let mut touched: HashMap<String, bool> = HashMap::new();
    for call in calls {
        let writes = tools.may_write_workspace(&call.name, &call.arguments);
        if let Some(path) = call.arguments["path"]
            .as_str()
            .filter(|p| !p.trim().is_empty())
        {
            let normalized = normalize_lexical_path(path);
            if let Some(&prev_writes) = touched.get(&normalized) {
                if writes || prev_writes {
                    return true;
                }
            } else {
                touched.insert(normalized, writes);
            }
        }
    }
    false
}

/// Actionable error returned to the model when it calls an unknown tool name,
/// suggesting the matching real tool when permitted and listing only visible
/// tools for this run.
pub(super) fn missing_tool_feedback(
    name: &str,
    run: &RunContext<'_>,
    tools: &ToolRegistry,
    editor: Option<&crate::editor_chat::Editor<'_>>,
) -> String {
    let schemas: Vec<_> = tools
        .names()
        .into_iter()
        .filter_map(crate::tools::schema)
        .collect();
    let visible: Vec<String> = tool_call_policy::visible_tools(run, schemas, editor, true, true)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|schema| schema["name"].as_str().map(str::to_owned))
        .collect();
    let has = |tool: &str| visible.iter().any(|item| item == tool);
    let hint = match name {
        "write" | "write_file" | "create_file" | "edit" | "edit_file" | "str_replace"
        | "str_replace_editor" | "apply_patch" | "patch"
            if has("attributed_edit") =>
        {
            Some("Use attributed_edit with path and after for a new file, or path and old_string/new_string for an existing file. Nothing was written.")
        }
        "bash" | "shell" | "sh" | "exec" | "run_command" | "execute" if has("managed_shell") => {
            Some("Use managed_shell to run shell commands.")
        }
        "read_file" | "view_file" | "cat" | "open_file" if has("read") => {
            Some("Use read with a checkout-relative path.")
        }
        "ls" | "list_dir" | "list_files" | "find" | "find_files" if has("glob") => {
            Some("Use glob with a checkout-relative pattern.")
        }
        "search" | "ripgrep" | "rg" | "find_in_files" | "grep_search" if has("grep") => {
            Some("Use grep to search file contents.")
        }
        "run_tests" if has("tests") => Some("Use tests to run the test suite."),
        _ => None,
    };
    if let Some(hint) = hint {
        format!("error: {name} is unavailable. {hint}")
    } else if visible.is_empty() {
        format!("error: missing tool: {name}. No tools are available in this run.")
    } else {
        format!(
            "error: missing tool: {name}. Available tools: {}.",
            visible.join(", ")
        )
    }
}

pub(super) fn emit_trace(
    store: Option<&TraceStore>,
    trace_id: &Option<String>,
    attempt_id: &str,
    agent: &str,
    kind: &str,
    detail: &str,
    revision: Option<String>,
) {
    if let (Some(store), Some(trace_id)) = (store, trace_id) {
        let _ = store.append(&trace_event(
            trace_id, attempt_id, agent, kind, detail, revision,
        ));
    }
}

pub(super) fn trace_event(
    trace_id: &str,
    attempt_id: &str,
    agent: &str,
    kind: &str,
    detail: &str,
    revision: Option<String>,
) -> TraceEvent {
    TraceEvent {
        at: Utc::now(),
        session_id: trace_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        agent: agent.to_owned(),
        kind: kind.to_owned(),
        detail: detail.to_owned(),
        revision,
    }
}

pub(super) fn notify(
    observer: Option<&(dyn Fn(crate::chat_model::ChatEvent) + Sync)>,
    event: crate::chat_model::ChatEvent,
) {
    if let Some(observer) = observer {
        observer(event);
    }
}

pub(super) fn release_provider_for_approval(
    kind: crate::run_context::RunKind,
    exact: bool,
    adapter: &dyn ModelAdapter,
) {
    use crate::run_context::RunKind;
    if exact && matches!(kind, RunKind::Chat | RunKind::Child) {
        adapter.yield_provider();
    }
}

// Model text is a preview. Live observers need the exact text to parse and
// format tool results before applying their own display rules.
pub(super) fn tool_feedback(
    observer: Option<&(dyn Fn(crate::chat_model::ChatEvent) + Sync)>,
    call: &ToolCall,
    raw: &str,
    view: std::borrow::Cow<'_, str>,
    limit: usize,
    resource_wait: Option<serde_json::Value>,
) -> String {
    if let Some(observer) = observer {
        observer(crate::chat_model::ChatEvent::ToolResult {
            id: call.id.clone(),
            name: call.name.clone(),
            output: raw.to_owned(),
            resource_wait,
        });
    }
    crate::compaction::bound_tool_text(view, limit)
}

pub(super) const REPLAYED_TOOL_PREFIX: &str = "[tool result] ";

/// Follow-up requests in a row for a reply that has no tool call and says that
/// the turn is not finished.
pub(super) const FOLLOW_UP_LIMIT: u32 = 3;
pub(super) const NUDGE: &str =
    "Your reply had no tool call and no final answer. Continue, or give the final answer.";
pub(super) const WRITTEN_TOOL_CALL_NUDGE: &str = "You wrote a tool call as plain text instead of calling a tool. Invoke tools using the native tool-calling interface (not XML or text tags), or provide a plain final answer.";
/// Stands for a blank reply, so that the roles still alternate.
pub(super) const NO_REPLY: &str = "[No reply.]";
pub(super) const EMPTY_REPLY: &str = "The model returned an empty reply.";
pub(super) const LIMIT_ROW: &str =
    "The turn ended after 3 follow-up requests without a final answer.";
pub(super) const NO_ANSWER_ROW: &str = "The model ended its turn without a final answer.";

pub(super) fn looks_like_written_tool_call(text: &str) -> bool {
    let trimmed = text.trim_end().trim_end_matches("```").trim_end();
    [
        "</tool_call>",
        "</tool_calls>",
        "</function>",
        "</invoke>",
        "<|tool_call_end|>",
    ]
    .iter()
    .any(|tag| trimmed.ends_with(tag))
}

/// Update the run-start system message with trusted global `<state>/AGENTS.md`
/// guidance only, announce newly loaded paths, and return delimited repository
/// guidance to place in a durable `ModelMessage::Context` message.
pub(super) fn refresh_instructions(
    message: &mut ModelMessage,
    system: &str,
    instructions: &mut crate::instructions::Instructions,
    observer: Option<&(dyn Fn(crate::chat_model::ChatEvent) + Sync)>,
) -> Option<String> {
    let global = instructions.render_global().unwrap_or_default();
    *message = ModelMessage::System(format!("{system}{global}"));
    let paths = instructions.take_new_paths();
    if !paths.is_empty() {
        notify(
            observer,
            crate::chat_model::ChatEvent::Instructions { paths },
        );
    }
    instructions.render_repo()
}

/// Guidance files loaded mid-run reach the model as appended history, never
/// as a rewrite of the system message: the system prompt must stay
/// byte-identical for the whole run (provider prompt caching). Returns the
/// loaded paths and the newly loaded text so the caller can append the text
/// after the batch's tool results (tool results stay next to their calls on
/// the wire) and record the paths as an audit row.
pub(super) fn load_touched_guidance(
    instructions: &mut crate::instructions::Instructions,
    observer: Option<&(dyn Fn(crate::chat_model::ChatEvent) + Sync)>,
) -> (Vec<String>, String) {
    let (paths, text) = instructions.take_new();
    if !paths.is_empty() {
        notify(
            observer,
            crate::chat_model::ChatEvent::Instructions {
                paths: paths.clone(),
            },
        );
    }
    (paths, text)
}

/// Audit row for guidance appended mid-run: a "system" transcript row that
/// chat replay skips, naming the loaded guidance paths so card transcripts
/// and the review UI show that nested guidance was loaded. The model never
/// sees the row; it mirrors the appended user message, and the guidance
/// itself moves into the next run's system prompt.
pub(super) fn record_guidance_audit(
    session: Option<(&crate::sessions::SessionRegistry, &str)>,
    paths: &[String],
) {
    let Some((sessions, id)) = session else {
        return;
    };
    let text = if paths.is_empty() {
        "Repository guidance loaded after the run started.".to_owned()
    } else {
        format!(
            "Repository guidance loaded after the run started: {}",
            paths.join(", ")
        )
    };
    let _ = sessions.append(id, "system", &text);
}

/// Persist one tool call with its result as a structured transcript entry:
/// role "tool", text JSON {name, arguments, output}. Readers format it;
/// the raw JSON stays available.
pub(crate) fn display_tool_arguments(
    name: &str,
    arguments: &serde_json::Value,
) -> serde_json::Value {
    if crate::agent_change_tool::is_tool(name) {
        return serde_json::json!({
            "name": arguments["name"].as_str()
                .filter(|name| crate::agents::validate_new_name(name).is_ok()),
            "scope": arguments["scope"].as_str()
                .filter(|scope| matches!(*scope, "project" | "global")),
        });
    }
    if crate::extension_change_tool::is_tool(name) {
        // The proposed content stays out of the transcript: the operator
        // reviews the redacted exact preview instead.
        return serde_json::json!({
            "name": arguments["name"].as_str()
                .filter(|name| !name.trim().is_empty()),
            "scope": arguments["scope"].as_str()
                .filter(|scope| matches!(*scope, "project" | "global")),
        });
    }
    if name == crate::sandbox_install::NAME {
        // The free-text reason stays out of the transcript: the operator
        // reviews the redacted exact preview instead.
        return serde_json::json!({
            "source": arguments["source"].as_str()
                .filter(|source| matches!(*source, "npm" | "pypi" | "crates.io" | "playwright" | "catalog")),
            "name": arguments["name"].as_str()
                .filter(|name| !name.trim().is_empty()),
            "version": arguments["version"].as_str()
                .filter(|version| !version.trim().is_empty()),
        });
    }
    if crate::working_context::is_tool(name) {
        return if name == "context_edit" {
            crate::working_context::display_args(arguments)
        } else {
            serde_json::json!({})
        };
    }
    let mut arguments = arguments.clone();
    #[cfg(target_os = "linux")]
    if matches!(name, "managed_shell" | "resource_run") {
        if let Some(object) = arguments.as_object_mut() {
            if let Some(command) = object.get("command").and_then(serde_json::Value::as_str) {
                let command = if object.contains_key("secret_env") {
                    "[REDACTED command]".into()
                } else {
                    crate::terminal::redact(command, &[])
                };
                object.insert("command".into(), command.into());
            }
            if object.contains_key("secret_env") {
                object.insert("secret_env".into(), "[REDACTED]".into());
            }
        }
    }
    arguments
}

/// One prepared exact proposal, whatever domain it belongs to. The agent
/// loop only shows its preview to the permission machinery, which binds the
/// approval to that exact preview; each domain's execute consumes its own
/// variant at commit time.
pub(super) enum PreparedExact {
    Agent(crate::agent_change_tool::Proposal),
    Extension(crate::extension_change_tool::Proposal),
    Install(crate::sandbox_install::Proposal),
}

impl PreparedExact {
    pub(super) fn preview(&self) -> &serde_json::Value {
        match self {
            Self::Agent(proposal) => &proposal.preview,
            Self::Extension(proposal) => &proposal.preview,
            Self::Install(proposal) => &proposal.preview,
        }
    }
}

pub(super) fn record_tool(
    sessions: Option<&SessionRegistry>,
    session_id: Option<&str>,
    call: &ToolCall,
    recorded_calls: &Mutex<std::collections::HashSet<String>>,
    output: &str,
    resource_wait: Option<serde_json::Value>,
    step: u64,
) {
    // Only finish_subagent can replace this entry. Validation failures
    // have no child transcript and must remain visible in the parent.
    let ToolCall {
        name,
        arguments,
        id,
    } = call;
    if name == "task"
        && recorded_calls
            .lock()
            .is_ok_and(|mut calls| calls.remove(id))
    {
        return;
    }
    if let (Some(sessions), Some(id)) = (sessions, session_id) {
        let arguments = display_tool_arguments(name, arguments);
        let mut entry = serde_json::json!({"name": name, "arguments": arguments, "output": output, "step": step});
        if let Some(wait) = resource_wait {
            entry["resource_wait"] = wait;
        }
        let _ = sessions.append(id, "tool", &entry.to_string());
    }
}

pub(super) fn collect_tool_images(
    feedback: &mut Vec<Option<(String, ImageInput)>>,
    ctx: &ToolContext<'_>,
    tool: &str,
    output: &str,
) {
    for image in ctx.tool_images(tool, output) {
        if feedback.len() >= 2 {
            let index = feedback.len() - 2;
            feedback[index] = None;
        }
        feedback.push(Some((tool.to_owned(), image)));
    }
}

pub(super) fn append_tool_images(
    messages: &mut Vec<ModelMessage>,
    positions: &mut VecDeque<usize>,
    feedback: Vec<Option<(String, ImageInput)>>,
) -> Option<usize> {
    let mut evicted = None::<usize>;
    // Protocols require all results for a multi-tool call before user content.
    for item in feedback {
        let Some((name, image)) = item else {
            messages.push(ModelMessage::User("[earlier image omitted]".into()));
            continue;
        };
        if positions.len() == 2 {
            let index = positions.pop_front().unwrap();
            messages[index] = ModelMessage::User("[earlier image omitted]".into());
            evicted = Some(evicted.map_or(index, |cur| cur.min(index)));
        }
        positions.push_back(messages.len());
        messages.push(ModelMessage::UserImages {
            text: format!("[image from {name}]"),
            images: vec![image],
        });
    }
    evicted
}

pub(super) fn strip_replies_after(
    messages: &mut Vec<ModelMessage>,
    after: usize,
    positions: &mut VecDeque<usize>,
    replayed: &mut std::collections::BTreeSet<usize>,
    replayed_tools: &mut std::collections::BTreeSet<usize>,
    initial_user_pos: &mut Option<usize>,
    latest_user_pos: &mut Option<usize>,
) {
    let mut removed = Vec::new();
    let mut idx = 0;
    messages.retain(|msg| {
        let drop = idx > after && matches!(msg, ModelMessage::Reply(_));
        if drop {
            removed.push(idx);
        }
        idx += 1;
        !drop
    });
    if removed.is_empty() {
        return;
    }
    let shift = |i: usize| i - removed.partition_point(|&r| r < i);
    for pos in positions.iter_mut() {
        *pos = shift(*pos);
    }
    *replayed = replayed.iter().copied().map(shift).collect();
    *replayed_tools = replayed_tools.iter().copied().map(shift).collect();
    if let Some(pos) = initial_user_pos.as_mut() {
        *pos = shift(*pos);
    }
    if let Some(pos) = latest_user_pos.as_mut() {
        *pos = shift(*pos);
    }
}
