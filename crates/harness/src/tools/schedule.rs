use super::*;

pub(super) fn call_schedule(
    args: &Value,
    ctx: &ToolContext,
    controller: Option<&crate::controller::Controller>,
) -> Result<ToolResult, ToolError> {
    use crate::scheduler::{ScheduleKind, ScheduleTarget};

    let store = ctx
        .services
        .schedules
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no schedule store".to_string()))?;
    let action = string_arg(args, "action")?;
    let profile = ctx
        .services
        .profile
        .as_deref()
        .map_or(crate::profiles::GENERAL, |p| &p.id);
    // An agent may only act inside its own project.
    let project = match (ctx.services.project.as_deref(), args["project_id"].as_str()) {
        (Some(owned), Some(requested)) if owned != requested => {
            return Err(ToolError::Denied(
                "project_id does not match the agent's project".to_string(),
            ))
        }
        (Some(owned), _) => Some(owned),
        (None, requested) => requested,
    };
    let output = match action {
        "list" => {
            let mut schedules = store.list(project).map_err(ToolError::Workspace)?;
            schedules.retain(|s| {
                s.profile_id == profile
                    && !matches!(
                        s.target,
                        ScheduleTarget::Goal { .. }
                            | ScheduleTarget::Recipe { .. }
                            | ScheduleTarget::HostProbe { .. }
                    )
            });
            serde_json::to_string(&schedules).unwrap_or_default()
        }
        "create" => {
            let project = project.ok_or_else(|| {
                ToolError::Workspace("schedules require a project scope".to_string())
            })?;
            let kind: ScheduleKind = serde_json::from_value(
                args.get("kind")
                    .cloned()
                    .unwrap_or(json!({"type":"interval","seconds":86400})),
            )
            .map_err(|e| ToolError::BadArguments(e.to_string()))?;
            let target: ScheduleTarget =
                serde_json::from_value(args.get("target").cloned().unwrap_or(Value::Null))
                    .map_err(|e| ToolError::BadArguments(e.to_string()))?;
            match &target {
                ScheduleTarget::Goal { .. }
                | ScheduleTarget::Recipe { .. }
                | ScheduleTarget::HostProbe { .. } => {
                    return Err(ToolError::Denied(
                        "Only the operator can manage goal, recipe, or host probe schedules."
                            .into(),
                    ));
                }
                ScheduleTarget::Card { id } => {
                    let board = ctx
                        .board
                        .as_ref()
                        .ok_or_else(|| ToolError::Workspace("no board".into()))?;
                    let card = board
                        .card(id)
                        .map_err(|err| ToolError::Workspace(err.to_string()))?;
                    if card.project_id != project || card.owner_profile != profile {
                        return Err(ToolError::Denied(
                            "Choose a card owned by the active profile.".into(),
                        ));
                    }
                }
                ScheduleTarget::Prompt { text } => {
                    if text.trim().is_empty() {
                        return Err(ToolError::BadArguments(
                            "a prompt schedule needs text".to_string(),
                        ));
                    }
                }
            };
            let created = store
                .create_for_profile(&target, project, kind, Utc::now(), profile)
                .map_err(ToolError::Workspace)?;
            serde_json::to_string(&created).unwrap_or_default()
        }
        "run" | "enable" | "disable" | "delete" => {
            let id = string_arg(args, "id")?;
            let schedule = store
                .get(id)
                .map_err(ToolError::Workspace)?
                .ok_or_else(|| ToolError::Workspace(format!("no schedule '{id}'")))?;
            if project.is_some_and(|project| schedule.project_id != project)
                || schedule.profile_id != profile
            {
                return Err(ToolError::Workspace(format!("no schedule '{id}'")));
            }
            if matches!(
                schedule.target,
                ScheduleTarget::Goal { .. }
                    | ScheduleTarget::Recipe { .. }
                    | ScheduleTarget::HostProbe { .. }
            ) {
                return Err(ToolError::Denied(
                    "Only the operator can manage goal, recipe, or host probe schedules.".into(),
                ));
            }
            match action {
                "run" => {
                    // A manual run dispatches through the guarded controller
                    // firing path and returns the actual outcome; it never
                    // advances the schedule on its own.
                    let controller = controller.ok_or_else(|| {
                        ToolError::EgressDenied(
                            "schedule run requires the permission-checked tool loop".into(),
                        )
                    })?;
                    let run = controller.run_schedule(id).map_err(ToolError::Workspace)?;
                    serde_json::to_string(&run).unwrap_or_default()
                }
                "enable" => {
                    let schedule = store
                        .set_enabled(id, args["enabled"].as_bool().unwrap_or(true))
                        .map_err(ToolError::Workspace)?;
                    serde_json::to_string(&schedule).unwrap_or_default()
                }
                "disable" => {
                    let schedule = store.set_enabled(id, false).map_err(ToolError::Workspace)?;
                    serde_json::to_string(&schedule).unwrap_or_default()
                }
                _ => {
                    store.delete(id).map_err(ToolError::Workspace)?;
                    json!({"id": id, "deleted": true}).to_string()
                }
            }
        }
        other => {
            return Err(ToolError::BadArguments(format!(
                "unknown schedule action '{other}'"
            )))
        }
    };
    Ok(ToolResult {
        output,
        log_handle: None,
        revision: None,
    })
}
