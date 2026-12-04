use super::{
    bad, ok, query_param, query_param_text,
    routes::{Call, EventMemory},
    Api,
};
use crate::profiles::MemoryMode;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mode {
    memory_mode: MemoryMode,
}

impl Api {
    pub(super) fn handle_event_memory(&self, op: EventMemory, call: &Call<'_>) -> (u16, String) {
        let ctl = &self.controller;
        let project = call.parts[2];
        if ctl.board.project(project).is_err() {
            return super::not_found("Unknown project.");
        }
        let board_stream = matches!(op, EventMemory::BoardEvents | EventMemory::PurgeBoard);
        let profile = if board_stream { "" } else { call.parts[4] };
        if !board_stream && profile.is_empty() {
            return super::not_found("Unknown profile.");
        }
        let response = (|| -> Result<Value, String> {
            let row = if board_stream {
                None
            } else {
                Some(ctl.profiles.get(project, profile)?)
            };
            let view = ctl.event_log.view(project, profile);
            let status = |mode| json!({"memory_mode":mode,"recording":ctl.event_log.health(),"has_history":ctl.event_log.has_history()});
            match op {
                EventMemory::Status => Ok(status(row.unwrap().config.memory_mode)),
                EventMemory::Mode => {
                    let mode: Mode = decode(call.body)?;
                    let row = row.unwrap();
                    if row.archived {
                        return Err("Select an active profile.".into());
                    }
                    if profile == crate::profiles::GENERAL {
                        ctl.profiles
                            .set_general_memory_mode(project, mode.memory_mode)?;
                    } else {
                        let mut config = row.config;
                        config.memory_mode = mode.memory_mode;
                        ctl.save_profile(project, Some(profile), config)?;
                    }
                    Ok(status(mode.memory_mode))
                }
                EventMemory::Events | EventMemory::BoardEvents => {
                    if matches!(op, EventMemory::BoardEvents) {
                        ctl.event_log.drain_board();
                    }
                    if !ctl.event_log.has_history() {
                        return Ok(json!({"hits":[],"truncated":false}));
                    }
                    let limit = number(call.path, "limit")?.unwrap_or(30).clamp(1, 100) as u32;
                    if let Some(query) =
                        query_param_text(call.path, "q").filter(|q| !q.trim().is_empty())
                    {
                        view.search(&query, limit)
                    } else if let Some(from) = number(call.path, "from")? {
                        view.read(from, number(call.path, "to")?.unwrap_or(i64::MAX), limit)
                    } else {
                        view.recent(number(call.path, "to")?.unwrap_or(i64::MAX), limit)
                    }
                }
                EventMemory::Facts => Ok(json!(if ctl.event_log.has_history() {
                    view.facts(false)?
                } else {
                    vec![]
                })),
                EventMemory::Episodes => Ok(json!(if ctl.event_log.has_history() {
                    view.episodes()?
                } else {
                    vec![]
                })),
                EventMemory::CreateFact => Ok(json!(view.create_fact(decode(call.body)?)?)),
                EventMemory::EditFact => {
                    Ok(json!(view.edit_fact(call.parts[7], decode(call.body)?)?))
                }
                EventMemory::DeleteFact => {
                    view.delete_fact(call.parts[7])?;
                    Ok(json!({"deleted":call.parts[7]}))
                }
                EventMemory::Purge | EventMemory::PurgeBoard => {
                    let seq = call
                        .parts
                        .last()
                        .unwrap()
                        .parse()
                        .map_err(|_| "Invalid event sequence.")?;
                    view.purge(seq)?;
                    Ok(json!({"purged":seq}))
                }
            }
        })();
        match response {
            Ok(value) if matches!(op, EventMemory::CreateFact) => (201, value.to_string()),
            Ok(value) => ok(value),
            Err(err) => bad(&err),
        }
    }
}

fn decode<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, String> {
    serde_json::from_str(raw).map_err(|_| "Invalid event memory request.".into())
}

fn number(path: &str, key: &str) -> Result<Option<i64>, String> {
    query_param(path, key)
        .map(|v| {
            v.parse()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("Invalid {key}."))
        })
        .transpose()
}
