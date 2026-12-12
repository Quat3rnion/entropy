use super::*;
use crate::{recipes, scheduler::ScheduleTarget};

impl Api {
    pub(super) fn handle_recipes(
        &self,
        operation: crate::server::routes::Recipes,
        project: &str,
        rest: &[&str],
        body: &str,
    ) -> (u16, String) {
        use crate::server::routes::Recipes::*;
        let c = &self.controller;
        let request = || {
            if body.trim().is_empty() {
                Ok(json!({}))
            } else {
                serde_json::from_str::<Value>(body).map_err(|err| err.to_string())
            }
        };
        let result = (|| -> Result<(u16, Value), String> {
            match operation {
                GetProjectsProjectRecipes => recipes::list(c, project).map(|value| (200, value)),
                GetProjectsProjectRecipesReferences => {
                    recipes::reference_view(c, project).map(|value| (200, value))
                }
                GetProjectsProjectRecipesSchedules => {
                    let rows: Vec<_> = c
                        .schedules
                        .list(Some(project))?
                        .into_iter()
                        .filter(|s| matches!(s.target, ScheduleTarget::Recipe { .. }))
                        .collect();
                    Ok((200, json!(rows)))
                }
                PostProjectsProjectRecipesSchedulesIdRun => {
                    let action = &rest[2];
                    let id = &rest[1];
                    let Some(schedule) = c.schedules.get(id)?.filter(|s| {
                        s.project_id == project && matches!(s.target, ScheduleTarget::Recipe { .. })
                    }) else {
                        return Ok((404, json!({"error":"Recipe schedule not found"})));
                    };
                    match *action {
                        "run" => {
                            recipes::fire(c, &schedule, false).map(|report| (200, json!(report)))
                        }
                        "enable" => {
                            let enabled = request()?["enabled"]
                                .as_bool()
                                .ok_or("enabled must be a boolean")?;
                            c.schedules
                                .set_enabled(id, enabled)
                                .map(|schedule| (200, json!(schedule)))
                        }
                        _ => {
                            c.schedules.delete(id)?;
                            c.queue.remove_target("schedule", id)?;
                            Ok((200, json!({"deleted":true})))
                        }
                    }
                }
                GetProjectsProjectRecipesName => {
                    let name = &rest[0];
                    recipes::detail(c, project, name).map(|value| (200, value))
                }
                PostProjectsProjectRecipesValidate => {
                    let payload = request()?;
                    let source = payload["source"]
                        .as_str()
                        .ok_or("source must be TOML text")?;
                    recipes::validate(c, project, source).map(|value| (200, value))
                }
                PutProjectsProjectRecipesName => {
                    let name = &rest[0];
                    let payload = request()?;
                    let source = payload["source"]
                        .as_str()
                        .ok_or("source must be TOML text")?;
                    recipes::save(c, project, name, source).map(|value| (200, value))
                }
                PostProjectsProjectRecipes => {
                    let payload = request()?;
                    let source = payload["source"]
                        .as_str()
                        .ok_or("source must be TOML text")?;
                    recipes::create(c, project, source).map(|value| (201, value))
                }
                PostProjectsProjectRecipesNameRun => {
                    let name = &rest[0];
                    let mut payload = request()?;
                    let input = recipes::parameters(
                        payload
                            .as_object_mut()
                            .and_then(|obj| obj.remove("parameters")),
                    )?;
                    let snapshot = recipes::prepare(c, project, name, input)?;
                    if let Some(hash) = payload.get("hash") {
                        if hash.as_str() != Some(&snapshot.pin.hash) {
                            return Ok((
                                409,
                                json!({"error":"The recipe changed. Reload it before starting a run."}),
                            ));
                        }
                    }
                    let card = recipes::enqueue(c, project, &snapshot, None)?;
                    let start = payload["start"].as_bool().unwrap_or(true);
                    let outcome = if start {
                        match crate::card_run::run_card(c, &card.id, &Default::default()) {
                            Ok(outcome) => json!(outcome),
                            Err(error) => json!({"status":"not_started","error":error}),
                        }
                    } else {
                        Value::Null
                    };
                    let card = c.board.card(&card.id).map_err(|e| e.to_string())?;
                    Ok((201, json!({"card":card,"outcome":outcome})))
                }
                PostProjectsProjectRecipesNameSchedule => {
                    let name = &rest[0];
                    let mut payload = request()?;
                    let input = recipes::parameters(
                        payload
                            .as_object_mut()
                            .and_then(|obj| obj.remove("parameters")),
                    )?;
                    let hash = payload["hash"]
                        .as_str()
                        .ok_or("Scheduling needs the recipe hash you reviewed.")?;
                    let kind = serde_json::from_value(payload["kind"].clone())
                        .map_err(|err| err.to_string())?;
                    // Bind the schedule to the exact revision the caller reviewed.
                    let snapshot = recipes::prepare(c, project, name, input)?;
                    if hash != snapshot.pin.hash {
                        return Ok((
                            409,
                            json!({"error":"The recipe changed. Reload it before creating a schedule."}),
                        ));
                    }
                    recipes::schedule_prepared(c, project, &snapshot, kind)
                        .map(|schedule| (201, json!(schedule)))
                }
            }
        })();
        result.map_or_else(
            |err| bad(&err),
            |(status, value)| (status, value.to_string()),
        )
    }
}
