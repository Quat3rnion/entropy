use super::*;

/// A JSON object field that must be a whole number from 1 to `max` when
/// present. Absent fields stay `Ok(None)` so callers keep their defaults;
/// anything else (including fractions and values that overflow i64) is an
/// error message the caller turns into a 400.
fn bounded_int_field(payload: &Value, key: &str, max: i64) -> Result<Option<i64>, String> {
    match payload.get(key) {
        None => Ok(None),
        Some(Value::Number(n)) if n.is_i64() => {
            let value = n.as_i64().unwrap_or(0);
            if (1..=max).contains(&value) {
                Ok(Some(value))
            } else {
                Err(format!(
                    "{key} must be a whole number from 1 to {max}, got {value}"
                ))
            }
        }
        Some(_) => Err(format!("{key} must be a whole number from 1 to {max}")),
    }
}

/// The JSON object body of a POST, or an error message for anything else.
fn object_body(body: &str) -> Result<Value, String> {
    let payload: Value = serde_json::from_str(body).map_err(|err| err.to_string())?;
    if payload.is_object() {
        Ok(payload)
    } else {
        Err("body must be a JSON object".to_owned())
    }
}

/// Closed runs that the run list returns when the request names no number.
const FINISHED_RUNS: u32 = 200;

impl Api {
    pub(super) fn handle_runs(
        &self,
        operation: crate::server::routes::Runs,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Runs::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetRuns => {
                let finished = match query_param(path, "finished") {
                    None => Ok(FINISHED_RUNS),
                    Some(value) => value.parse(),
                };
                let Ok(finished) = finished else {
                    return bad("finished must be a whole number");
                };
                let runs = match query_param_text(path, "attempt") {
                    Some(attempt) => self
                        .controller
                        .lifecycle
                        .run_for_attempt(&attempt)
                        .map(|run| run.into_iter().collect()),
                    None => self.controller.lifecycle.list_recent(finished),
                };
                match runs {
                    Ok(runs) => ok(json!(runs)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetRunsRunId => {
                let run_id = &parts[2];
                match self.controller.lifecycle.get(run_id) {
                    Ok(Some(run)) => ok(json!(run)),
                    Ok(None) => not_found(run_id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostRunsRunIdHeartbeat => {
                let run_id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let note = payload["note"].as_str().unwrap_or("operator heartbeat");
                match self.controller.heartbeat(run_id, note) {
                    Ok(()) => ok(json!({"run_id": run_id, "status": "active"})),
                    Err(err) => bad(&err),
                }
            }
            PostRunsRunIdTerminal => {
                let run_id = &parts[2];
                let payload = match object_body(body) {
                    Ok(payload) => payload,
                    Err(err) => return bad(&err),
                };
                let kind = match payload.get("kind") {
                    Some(Value::String(k)) => match k.as_str() {
                        "completed" => crate::lifecycle::TerminalKind::Completed,
                        "review" => crate::lifecycle::TerminalKind::Review,
                        "blocked" => crate::lifecycle::TerminalKind::Blocked,
                        other => {
                            return bad(&format!(
                                "unknown terminal kind {other:?}: expected completed, review or blocked"
                            ))
                        }
                    },
                    _ => {
                        return bad(
                            "terminal handoff must name a kind: completed, review or blocked",
                        )
                    }
                };
                match self.controller.terminal(run_id, kind) {
                    Ok(()) => ok(json!({"run_id": run_id, "terminal": format!("{kind:?}")})),
                    Err(err) => bad(&err),
                }
            }
            PostRunsReclaim => {
                let payload = match object_body(body) {
                    Ok(payload) => payload,
                    Err(err) => return bad(&err),
                };
                // A zero or negative threshold would reclaim live workers, so the
                // bounds are checked before any run moves. A worker reports before
                // each tool call, and one call can be silent for minutes.
                let seconds = match bounded_int_field(&payload, "timeout_secs", 86_400) {
                    Ok(Some(value)) => value,
                    Ok(None) => 600,
                    Err(err) => return bad(&err),
                };
                let limit = match bounded_int_field(&payload, "failure_limit", 100) {
                    Ok(Some(value)) => value as u32,
                    Ok(None) => 2,
                    Err(err) => return bad(&err),
                };
                let project = match payload.get("project_id") {
                    None => None,
                    Some(Value::String(id)) if !id.is_empty() => Some(id.as_str()),
                    Some(_) => return bad("project_id must be the ID of a project"),
                };
                match self.controller.reclaim_stale(
                    chrono::Duration::seconds(seconds),
                    limit,
                    project,
                ) {
                    Ok(result) => ok(json!(result)),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
