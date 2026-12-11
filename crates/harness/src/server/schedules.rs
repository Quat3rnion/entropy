use super::*;

impl Api {
    pub(super) fn handle_schedules(
        &self,
        operation: crate::server::routes::Schedules,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Schedules::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetSchedules => {
                let project = query_param(path, "project");
                match self.controller.schedules.list(project.as_deref()) {
                    Ok(mut schedules) => {
                        schedules.retain(|s| {
                            !matches!(
                                s.target,
                                crate::scheduler::ScheduleTarget::Goal { .. }
                                    | crate::scheduler::ScheduleTarget::Recipe { .. }
                                    | crate::scheduler::ScheduleTarget::HostProbe { .. }
                            )
                        });
                        ok(json!(schedules))
                    }
                    Err(err) => bad(&err),
                }
            }
            PostSchedules => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                if payload["target"]["type"] == "goal" {
                    return bad("Manage heartbeat schedules in Goals.");
                }
                if payload["target"]["type"] == "recipe" {
                    return bad("Manage recipe schedules in Recipes.");
                }
                if payload["target"]["type"] == "host_probe" {
                    return bad("Manage host probe schedules in Hosts.");
                }
                let kind = if payload["kind"]["type"].as_str() == Some("daily") {
                    crate::scheduler::ScheduleKind::Daily {
                        time: payload["kind"]["time"].as_str().unwrap_or("").to_string(),
                    }
                } else {
                    crate::scheduler::ScheduleKind::Interval {
                        seconds: payload["kind"]["seconds"].as_u64().unwrap_or(3600),
                    }
                };
                let from = chrono::Utc::now();
                let project_id = payload["project_id"].as_str().unwrap_or("");
                let created = self.controller.agents.with_definition_bindings(|| {
                    use crate::scheduler::ScheduleTarget;
                    let requested = payload["profile_id"].as_str();
                    let (target, profile) = if payload["target"]["type"].as_str() == Some("prompt")
                    {
                        (
                            ScheduleTarget::Prompt {
                                text: payload["target"]["text"].as_str().unwrap_or("").into(),
                            },
                            self.controller.active_profile(
                                project_id,
                                requested.unwrap_or(crate::profiles::GENERAL),
                            )?,
                        )
                    } else {
                        let id = payload["target"]["id"]
                            .as_str()
                            .or_else(|| payload["card_id"].as_str())
                            .unwrap_or("");
                        let card = self.controller.board.card(id).map_err(|e| e.to_string())?;
                        if card.project_id != project_id
                            || requested.is_some_and(|p| p != card.owner_profile)
                        {
                            return Err("Choose a card owned by the schedule profile.".into());
                        }
                        (
                            ScheduleTarget::Card { id: id.into() },
                            self.controller
                                .active_profile(project_id, &card.owner_profile)?,
                        )
                    };
                    self.controller.schedules.create_for_profile(
                        &target,
                        project_id,
                        kind,
                        from,
                        &profile.id,
                    )
                });
                match created {
                    Ok(schedule) => (201, serde_json::to_string(&schedule).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            PostSchedulesRunDue => match self.controller.run_due_schedules() {
                Ok(runs) => ok(json!(runs)),
                Err(err) => bad(&err),
            },
            PostSchedulesIdRun => {
                let id = &parts[2];
                match self.controller.run_schedule(id) {
                    Ok(run) => ok(json!(run)),
                    Err(err) => bad(&err),
                }
            }
            PostSchedulesIdEnable => {
                let id = &parts[2];
                if let Err(err) = self.standalone_schedule(id) {
                    return bad(&err);
                }
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self
                    .controller
                    .schedules
                    .set_enabled(id, payload["enabled"].as_bool().unwrap_or(true))
                {
                    Ok(schedule) => ok(json!(schedule)),
                    Err(err) => bad(&err),
                }
            }
            DeleteSchedulesId => {
                let id = &parts[2];
                if let Err(err) = self.standalone_schedule(id) {
                    return bad(&err);
                }
                match self.controller.schedules.delete(id) {
                    Ok(()) => {
                        if let Err(err) = self.controller.queue.remove_target("schedule", id) {
                            return bad(&err);
                        }
                        ok(json!({"id": id, "deleted": true}))
                    }
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
