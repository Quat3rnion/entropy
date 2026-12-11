use super::*;

impl Api {
    pub(super) fn handle_runs(
        &self,
        operation: crate::server::routes::Runs,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Runs::*;
        let routes::Call { parts, body, .. } = *call;
        match operation {
            GetRuns => match self.controller.lifecycle.list() {
                Ok(runs) => ok(json!(runs)),
                Err(err) => bad(&err.to_string()),
            },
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
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let kind = match payload["kind"].as_str().unwrap_or("completed") {
                    "review" => crate::lifecycle::TerminalKind::Review,
                    "blocked" => crate::lifecycle::TerminalKind::Blocked,
                    _ => crate::lifecycle::TerminalKind::Completed,
                };
                match self.controller.terminal(run_id, kind) {
                    Ok(()) => ok(json!({"run_id": run_id, "terminal": format!("{kind:?}")})),
                    Err(err) => bad(&err),
                }
            }
            PostRunsReclaim => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let seconds = payload["timeout_secs"].as_i64().unwrap_or(60) as i64;
                let limit = payload["failure_limit"].as_u64().unwrap_or(2) as u32;
                match self
                    .controller
                    .reclaim_stale(chrono::Duration::seconds(seconds), limit)
                {
                    Ok(result) => ok(json!(result)),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
