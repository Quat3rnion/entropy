use super::*;

pub(super) fn skill_scope(
    ctx: &ToolContext,
    requested: Option<&str>,
) -> Result<ExtensionScope, ToolError> {
    match requested {
        Some("user") => Ok(ExtensionScope::User),
        None | Some("project") => ctx
            .services
            .project
            .as_ref()
            .map(|id| ExtensionScope::Project(id.clone()))
            .ok_or_else(|| ToolError::Workspace("no project scope".to_string())),
        Some(other) => Err(ToolError::BadArguments(format!(
            "invalid skill scope '{other}' (expected 'project' or 'user')"
        ))),
    }
}

fn scope_visible(scope: &ExtensionScope, project: Option<&str>) -> bool {
    match scope {
        ExtensionScope::User => true,
        ExtensionScope::Project(id) => project == Some(id.as_str()),
    }
}

pub(super) fn find_skill(
    manager: &ExtensionManager,
    name: &str,
    scope: &ExtensionScope,
) -> Result<crate::extension_catalog::ExtensionRecord, ToolError> {
    let filter = match scope {
        ExtensionScope::User => Some("user".to_string()),
        ExtensionScope::Project(id) => Some(id.clone()),
    };
    manager
        .list(filter.as_deref(), Some(ExtensionKind::Skill))
        .map_err(ToolError::Workspace)?
        .into_iter()
        .find(|record| record.name == name)
        .ok_or_else(|| ToolError::Workspace(format!("no skill named '{name}' in this scope")))
}

pub(crate) fn validate_skill(content: &str) -> Result<(), ToolError> {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---") {
        return Err(ToolError::BadArguments(
            "SKILL.md must start with YAML frontmatter".to_string(),
        ));
    }
    let end = trimmed[3..]
        .find("\n---")
        .ok_or_else(|| ToolError::BadArguments("SKILL.md frontmatter is not closed".to_string()))?;
    let front = &trimmed[3..3 + end];
    for field in ["name:", "description:"] {
        let found = front.lines().any(|line| {
            line.trim_start().starts_with(field)
                && line.trim_start()[field.len()..].trim().len() > 0
        });
        if !found {
            return Err(ToolError::BadArguments(format!(
                "SKILL.md frontmatter requires '{field}'"
            )));
        }
    }
    scan_content(content)?;
    Ok(())
}

pub(super) fn call_skill_manage(args: &Value, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
    if ctx
        .services
        .profile
        .as_deref()
        .is_some_and(crate::profiles::Profile::specialist)
    {
        return Err(ToolError::Denied(
            "Only General can propose changes to the project skill catalog.".into(),
        ));
    }
    let manager = ctx
        .services
        .extensions
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no extension manager".to_string()))?;
    let action = string_arg(args, "action")?;
    let name = string_arg(args, "name")?;
    let scope = skill_scope(ctx, args["scope"].as_str())?;
    let source = format!("agent:{}/session:{}", ctx.owner, ctx.card_id);
    let own = match &ctx.services.project {
        Some(id) => ExtensionScope::Project(id.clone()),
        None => ExtensionScope::User,
    };
    // A user-scope proposal stays inactive until an operator trusts it.
    if scope != own && !(action == "create" && scope == ExtensionScope::User) {
        return Err(ToolError::Denied(
            "skill_manage can change only the skills of the current project.".into(),
        ));
    }
    match action {
        "create" => {
            let content = string_arg(args, "content")?;
            validate_skill(content)?;
            let config = json!({"instructions": content, "files": {}});
            let record = manager
                .add_catalog(ExtensionKind::Skill, name, &source, scope, config)
                .map_err(ToolError::Workspace)?;
            Ok(ToolResult {
                output: json!({
                    "id": record.id, "name": record.name, "status": record.status,
                    "trusted": record.trusted,
                    "note": "Skill is proposed only. An operator must trust and enable it before agents can use it."
                })
                .to_string(),
                log_handle: None,
                revision: None,
            })
        }
        "patch" => {
            let record = find_skill(manager, name, &scope)?;
            let old = string_arg(args, "old_string")?;
            let instructions = record.config["instructions"]
                .as_str()
                .ok_or_else(|| ToolError::Workspace("skill has no instructions".to_string()))?;
            if instructions.matches(old).count() != 1 {
                return Err(ToolError::BadArguments(
                    "old_string must match exactly once".to_string(),
                ));
            }
            let replacement = string_arg(args, "new_string")?;
            let updated = instructions.replacen(old, replacement, 1);
            validate_skill(&updated)?;
            let mut config = record.config.clone();
            config["instructions"] = json!(updated);
            let saved = manager
                .propose_config(&record.id, config)
                .map_err(ToolError::Workspace)?;
            Ok(ToolResult {
                output: json!({"id": saved.id, "name": saved.name, "patched": true, "trusted": saved.trusted}).to_string(),
                log_handle: None,
                revision: None,
            })
        }
        "delete" => {
            let record = find_skill(manager, name, &scope)?;
            manager
                .remove_proposal(&record.id)
                .map_err(ToolError::Workspace)?;
            Ok(ToolResult {
                output: json!({"name": name, "deleted": true}).to_string(),
                log_handle: None,
                revision: None,
            })
        }
        "write_file" | "remove_file" => {
            let record = find_skill(manager, name, &scope)?;
            let path = string_arg(args, "file_path")?;
            if path.starts_with('/') || path.split('/').any(|part| part == ".." || part.is_empty())
            {
                return Err(ToolError::BadArguments(
                    "file_path must be a relative path inside the skill".to_string(),
                ));
            }
            let mut config = record.config.clone();
            let mut files = config["files"].as_object().cloned().unwrap_or_default();
            if action == "write_file" {
                let content = string_arg(args, "file_content")?;
                scan_content(content)?;
                files.insert(path.to_string(), json!(content));
            } else if files.remove(path).is_none() {
                return Err(ToolError::BadArguments(format!("no file '{path}'")));
            }
            config["files"] = json!(files);
            let saved = manager
                .propose_config(&record.id, config)
                .map_err(ToolError::Workspace)?;
            Ok(ToolResult {
                output:
                    json!({"name": name, "file": path, "action": action, "trusted": saved.trusted})
                        .to_string(),
                log_handle: None,
                revision: None,
            })
        }
        other => Err(ToolError::BadArguments(format!(
            "unknown skill_manage action '{other}'"
        ))),
    }
}

pub(super) fn call_skills_list(ctx: &ToolContext) -> Result<ToolResult, ToolError> {
    let manager = ctx
        .services
        .extensions
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no extension manager".to_string()))?;
    let records = manager
        .list(None, Some(ExtensionKind::Skill))
        .map_err(ToolError::Workspace)?;
    let summary: Vec<Value> = records
        .into_iter()
        .filter(|record| match ctx.services.profile.as_deref() {
            Some(profile) => {
                profile.can_use_skill(record)
                    && ctx
                        .services
                        .project
                        .as_deref()
                        .is_none_or(|project| scope_visible(&record.scope, Some(project)))
            }
            None => {
                !crate::skills_hub::is_managed(record)
                    && scope_visible(&record.scope, ctx.services.project.as_deref())
            }
        })
        .map(|record| {
            json!({
                "id": record.id, "name": record.name, "scope": record.scope,
                "status": record.status, "trusted": record.trusted
            })
        })
        .collect();
    Ok(ToolResult {
        output: serde_json::to_string(&summary).unwrap_or_default(),
        log_handle: None,
        revision: None,
    })
}

pub(super) fn call_skill_view(args: &Value, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
    let manager = ctx
        .services
        .extensions
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no extension manager".to_string()))?;
    let name = string_arg(args, "name")?;
    let scope = skill_scope(ctx, args["scope"].as_str())?;
    let record = if let Some(profile) = ctx.services.profile.as_deref().filter(|p| p.specialist()) {
        manager
            .list(None, Some(ExtensionKind::Skill))
            .map_err(ToolError::Workspace)?
            .into_iter()
            .find(|record| {
                record.name == name && record.scope == scope && profile.can_use_skill(record)
            })
            .ok_or_else(|| {
                ToolError::Denied("That skill is not granted to the active profile.".into())
            })?
    } else {
        let record = find_skill(manager, name, &scope)?;
        if ctx
            .services
            .profile
            .as_deref()
            .is_some_and(|profile| !profile.can_use_skill(&record))
        {
            return Err(ToolError::Denied(
                "That skill is not granted to the active profile.".into(),
            ));
        }
        record
    };
    if crate::skills_hub::is_managed(&record)
        && ctx
            .services
            .profile
            .as_deref()
            .is_none_or(|p| !crate::skills_hub::permits_content(p, &record))
    {
        return Err(ToolError::Denied(
            "That skill is not granted to the active profile.".into(),
        ));
    }
    Ok(ToolResult {
        output: json!({
            "id": record.id, "name": record.name, "scope": record.scope,
            "status": record.status, "trusted": record.trusted,
            "instructions": record.config["instructions"],
            "version": record.config["hub"]["version"],
            "files": record.config["files"]
        })
        .to_string(),
        log_handle: None,
        revision: None,
    })
}
