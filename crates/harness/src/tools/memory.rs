use super::*;

pub(super) fn knowledge_scope(ctx: &ToolContext, target: &str) -> Result<MemoryScope, ToolError> {
    match target {
        "user" => Ok(MemoryScope::Global),
        "memory" | "project" => match &ctx.services.project {
            Some(id) => Ok(MemoryScope::Project { id: id.clone() }),
            None => match &ctx.services.agent {
                Some(id) => Ok(MemoryScope::Agent { id: id.clone() }),
                None => Ok(MemoryScope::Global),
            },
        },
        "agent" => ctx
            .services
            .agent
            .as_ref()
            .map(|id| MemoryScope::Agent { id: id.clone() })
            .ok_or_else(|| ToolError::Workspace("no agent scope".to_string())),
        "session" => Ok(MemoryScope::Session {
            id: ctx.card_id.clone(),
        }),
        other => Err(ToolError::BadArguments(format!(
            "unknown memory target '{other}'"
        ))),
    }
}

pub(super) fn call_event_memory(
    tool: Builtin,
    args: &Value,
    ctx: &ToolContext,
) -> Result<ToolResult, ToolError> {
    let view = ctx.services.event_memory.as_ref().ok_or_else(|| {
        ToolError::Workspace("Event-log memory needs an active controller scope.".into())
    })?;
    let keys = match tool {
        Builtin::EventMemoryDescribe => &[][..],
        Builtin::EventMemorySearch => &["query", "limit"],
        Builtin::EventMemoryRead => &["from_seq", "to_seq", "limit"],
        Builtin::EventMemoryQuery => &["sql"],
        _ => unreachable!("not an event memory tool"),
    };
    if args
        .as_object()
        .is_none_or(|args| args.keys().any(|key| !keys.contains(&key.as_str())))
    {
        return Err(ToolError::BadArguments(
            "Unexpected event memory argument.".into(),
        ));
    }
    let limit = match args.get("limit") {
        None => 20,
        Some(value) => value
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| ToolError::BadArguments("Limit must be from 1 to 100.".into()))?
            as u32,
    };
    let output = match tool {
        Builtin::EventMemoryDescribe => Ok(view.describe()),
        Builtin::EventMemorySearch => view.search(Builtin::arg_str(args, "query")?, limit),
        Builtin::EventMemoryRead => {
            let from = args["from_seq"]
                .as_i64()
                .ok_or_else(|| ToolError::BadArguments("Enter a starting sequence.".into()))?;
            let to = args
                .get("to_seq")
                .map(|v| {
                    v.as_i64()
                        .ok_or_else(|| ToolError::BadArguments("Enter an ending sequence.".into()))
                })
                .transpose()?
                .unwrap_or(i64::MAX);
            view.read(from, to, limit)
        }
        Builtin::EventMemoryQuery => view.query(Builtin::arg_str(args, "sql")?),
        _ => unreachable!("not an event memory tool"),
    }
    .map_err(ToolError::Workspace)?;
    Ok(ToolResult {
        output: output.to_string(),
        log_handle: None,
        revision: None,
    })
}

fn unit_float(operation: &Value, key: &str, default: f64) -> Result<f64, ToolError> {
    match operation.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => {
            let v = value.as_f64().ok_or_else(|| {
                ToolError::BadArguments(format!("{key} must be a finite number in 0.0..=1.0"))
            })?;
            if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                return Err(ToolError::BadArguments(format!(
                    "{key} must be a finite number in 0.0..=1.0"
                )));
            }
            Ok(v)
        }
    }
}

fn nonempty_string_arg<'a>(value: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    let text = string_arg(value, key)?;
    if text.is_empty() {
        return Err(ToolError::BadArguments(format!(
            "'{key}' must be non-empty"
        )));
    }
    Ok(text)
}

pub(super) fn call_memory(args: &Value, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
    let store = ctx
        .services
        .memory
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no memory store".to_string()))?;
    let target = string_arg(args, "target")?;
    let scope = knowledge_scope(ctx, target)?;
    let operations = args
        .get("operations")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::BadArguments("missing operations array".to_string()))?;
    if operations.len() > 32 {
        return Err(ToolError::BadArguments(
            "at most 32 operations per call".to_string(),
        ));
    }
    // Validate every operation before the first write: a later invalid
    // operation must not leave earlier writes committed without a report.
    let plan = operations
        .iter()
        .map(|operation| {
            let action = string_arg(operation, "action")?;
            match action {
                "add" => {
                    let content = string_arg(operation, "content")?;
                    scan_content(content)?;
                    let title = operation["title"].as_str().unwrap_or(content);
                    let title = title.lines().next().unwrap_or(title);
                    let kind: MemoryKind =
                        serde_json::from_value(json!(operation["kind"].as_str().unwrap_or("fact")))
                            .map_err(|e| ToolError::BadArguments(e.to_string()))?;
                    let mut tags: Vec<String> =
                        serde_json::from_value(operation.get("tags").cloned().unwrap_or(json!([])))
                            .map_err(|e| ToolError::BadArguments(e.to_string()))?;
                    tags.truncate(16);
                    let now = Utc::now();
                    Ok(MemoryBatch::Add(MemoryEntry {
                        id: String::new(),
                        title: title.chars().take(60).collect(),
                        body: content.to_string(),
                        kind,
                        scope: scope.clone(),
                        tags,
                        source: format!("agent:{}/session:{}", ctx.owner, ctx.card_id),
                        evidence: vec![MemoryEvidence {
                            quote: content.to_string(),
                            source: format!("tool:memory:{}", ctx.card_id),
                        }],
                        salience: unit_float(operation, "salience", 0.7)?,
                        confidence: unit_float(operation, "confidence", 0.7)?,
                        status: MemoryStatus::Active,
                        superseded_by: None,
                        pinned: false,
                        access_count: 0,
                        created_at: now,
                        updated_at: now,
                        last_accessed: None,
                    }))
                }
                "patch" => {
                    let old = nonempty_string_arg(operation, "old_text")?;
                    let content = string_arg(operation, "content")?;
                    scan_content(content)?;
                    Ok(MemoryBatch::Patch {
                        old: old.to_string(),
                        content: content.to_string(),
                    })
                }
                "remove" => Ok(MemoryBatch::Remove {
                    old: nonempty_string_arg(operation, "old_text")?.to_string(),
                }),
                other => Err(ToolError::BadArguments(format!(
                    "unknown memory action '{other}'"
                ))),
            }
        })
        .collect::<Result<Vec<_>, ToolError>>()?;
    let mut added = Vec::new();
    let mut patched = Vec::new();
    let mut removed = Vec::new();
    for (index, operation) in plan.iter().enumerate() {
        let outcome: Result<(), ToolError> = match operation {
            MemoryBatch::Add(entry) => store
                .upsert(entry)
                .map(|saved| added.push(saved.id))
                .map_err(|e| ToolError::Workspace(e.to_string())),
            MemoryBatch::Patch { old, content } => match memory_match(store, &scope, old) {
                Ok(mut entry) => {
                    entry.body = entry.body.replacen(old, content, 1);
                    store
                        .upsert(&entry)
                        .map(|saved| patched.push(saved.id))
                        .map_err(|e| ToolError::Workspace(e.to_string()))
                }
                Err(err) => Err(err),
            },
            MemoryBatch::Remove { old } => match memory_match(store, &scope, old) {
                Ok(entry) => store
                    .retract(&entry.id)
                    .map(|()| removed.push(entry.id))
                    .map_err(|e| ToolError::Workspace(e.to_string())),
                Err(err) => Err(err),
            },
        };
        if let Err(err) = outcome {
            return Err(partial_memory_failure(
                index + 1,
                plan.len(),
                err,
                &added,
                &patched,
                &removed,
            ));
        }
    }
    Ok(ToolResult {
        output: serde_json::to_string(&json!({
            "target": target, "scope": scope, "added": added,
            "patched": patched, "removed": removed
        }))
        .unwrap_or_default(),
        log_handle: None,
        revision: None,
    })
}

/// One validated memory batch operation. Argument validation happens for the
/// whole batch before any write; `patch` and `remove` resolve their target at
/// apply time against the live store, so an entry added earlier in the same
/// batch stays patchable.
pub(super) enum MemoryBatch {
    Add(MemoryEntry),
    Patch { old: String, content: String },
    Remove { old: String },
}

pub(super) fn memory_match(
    store: &MemoryGraphStore,
    scope: &MemoryScope,
    old: &str,
) -> Result<MemoryEntry, ToolError> {
    let filter = crate::memory_graph::MemoryFilter {
        scope: Some(scope.clone()),
        include_inactive: false,
        limit: 0,
        ..Default::default()
    };
    let matches: Vec<MemoryEntry> = store
        .list(&filter)
        .map_err(|e| ToolError::Workspace(e.to_string()))?
        .into_iter()
        .filter(|entry| entry.body.contains(old))
        .collect();
    if matches.len() != 1 {
        return Err(ToolError::BadArguments(format!(
            "'old_text' matched {} entries; it must match exactly one",
            matches.len()
        )));
    }
    Ok(matches.into_iter().next().expect("exactly one match"))
}

/// A mid-batch failure must never be silent: the error names the failed
/// operation and every ID committed before it.
pub(super) fn partial_memory_failure(
    index: usize,
    total: usize,
    err: ToolError,
    added: &[String],
    patched: &[String],
    removed: &[String],
) -> ToolError {
    let detail = format!(
        "memory batch operation {index} of {total} failed: {err}; committed before the failure: {}",
        json!({"added": added, "patched": patched, "removed": removed})
    );
    match err {
        ToolError::BadArguments(_) => ToolError::BadArguments(detail),
        _ => ToolError::Workspace(detail),
    }
}

pub(super) fn call_dream(args: &Value, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
    let store = ctx
        .services
        .memory
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no memory store".to_string()))?;
    // A sweep without a scope reads and rewrites every memory in the store.
    let target = args["scope"].as_str().unwrap_or("memory");
    if target == "project" && ctx.services.project.is_none() {
        return Err(ToolError::Workspace("no project scope".to_string()));
    }
    let options = crate::dream::DreamOptions {
        scope: Some(knowledge_scope(ctx, target)?),
        limit: args["limit"].as_u64().unwrap_or(20).min(100) as usize,
        min_score: args["min_score"].as_f64().unwrap_or(0.75),
        min_recall: args["min_recall"].as_u64().unwrap_or(2),
        max_age_days: args["max_age_days"].as_i64().unwrap_or(30),
        apply: args["apply"].as_bool().unwrap_or(false),
    };
    let report = crate::dream::sweep(store, &options).map_err(ToolError::Workspace)?;
    Ok(ToolResult {
        output: serde_json::to_string(&report).unwrap_or_default(),
        log_handle: None,
        revision: None,
    })
}
