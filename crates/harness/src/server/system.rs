use super::*;
use crate::dispatch::Decision;

impl Api {
    pub(super) fn handle_system(
        &self,
        operation: crate::server::routes::System,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::System::*;
        let routes::Call {
            method,
            parts,
            path,
            body,
            ..
        } = *call;
        match operation {
            GetHealth => {
                let mut health = json!({
                    "status": "ok",
                    "sandbox_warmup": self.controller.sandbox_warmup_status(),
                    "storage": self.controller.storage_health,
                    "event_log": self.controller.event_log.health(),
                    "version": env!("CARGO_PKG_VERSION"),
                });
                if self.controller.on_phone() {
                    health["platform"] = json!("android_local");
                }
                ok(health)
            }
            // The canonical contract, generated from the route catalogue once
            // and cached; no saved artifact is embedded at build time.
            GetOpenapiJson => (200, crate::server::openapi::served().into()),
            PostExportTrajectories => match serde_json::from_str(body) {
                Ok(filters) => match trajectories::export(&self.controller, filters) {
                    Ok(payload) => (200, payload),
                    Err(trajectories::Error::Filter(error)) => bad(error),
                    Err(trajectories::Error::Storage) => (
                        500,
                        json!({"error":"Could not read export data safely."}).to_string(),
                    ),
                },
                Err(_) => bad("Invalid trajectory export filters."),
            },
            GetSandbox => ok(json!(crate::sandbox::runtime_for(self.controller.platform))),
            GetWorkspaceRoots => {
                if method == "PUT" {
                    #[derive(serde::Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct RootsRequest {
                        roots: Vec<std::path::PathBuf>,
                    }
                    let request: RootsRequest = match serde_json::from_str(body) {
                        Ok(request) => request,
                        Err(err) => return bad(&format!("Invalid workspace roots request: {err}")),
                    };
                    return match self.controller.workspace_roots.replace(&request.roots) {
                        Ok(roots) => ok(json!({"roots": roots})),
                        Err(err) => bad(&err),
                    };
                }
                match self.controller.workspace_roots.list() {
                    Ok(roots) => ok(json!({"roots": roots})),
                    Err(err) => bad(&err),
                }
            }
            // One scope: ?card=ID, ?session=ID or ?project=ID (project chat).
            GetContext => {
                let scope = [
                    ("card", "card"),
                    ("session", "session"),
                    ("project", "chat"),
                ]
                .into_iter()
                .find_map(|(param, scope)| query_param(path, param).map(|id| (scope, id)));
                match scope {
                    Some((scope, id)) => match self.controller.usage.context(scope, &id) {
                        Ok(snapshot) => ok(json!(snapshot)),
                        Err(err) => bad(&err),
                    },
                    None => bad("give card, session or project"),
                }
            }
            PostOtlpExport => {
                let Some(exporter) = &self.controller.otlp else {
                    return bad("OTLP export is not configured");
                };
                let spans: Vec<crate::otlp::GenAiSpan> = match serde_json::from_str(body) {
                    Ok(spans) => spans,
                    Err(err) => return bad(&err.to_string()),
                };
                match exporter.export(&spans) {
                    Ok(()) => ok(json!({"exported": spans.len()})),
                    Err(err) => bad(&err),
                }
            }
            GetReadiness => ok(self.controller.readiness()),
            GetSkills => match self
                .controller
                .extensions
                .list(None, Some(crate::extension_catalog::ExtensionKind::Skill))
            {
                Ok(records) => ok(json!(records
                    .into_iter()
                    .filter(|r| !crate::skills_hub::is_managed(r))
                    .collect::<Vec<_>>())),
                Err(err) => bad(&err),
            },
            PostMaintenancePrune => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let days = payload["keep_days"].as_u64().unwrap_or(30).clamp(1, 3650);
                match self.controller.prune_history(days) {
                    Ok(report) => ok(json!(report)),
                    Err(err) => bad(&err),
                }
            }
            DeleteSectionsSectionId => {
                let section_id = &parts[2];
                match self.controller.sections.delete(section_id) {
                    Ok(()) => ok(json!({"id": section_id, "deleted": true})),
                    Err(err) => bad(&err),
                }
            }
            PostTick => {
                #[derive(serde::Deserialize)]
                struct TickRequest {
                    project_id: String,
                    #[serde(default)]
                    external_worker: bool,
                }
                let request: TickRequest = match serde_json::from_str(body) {
                    Ok(request) => request,
                    Err(err) => return bad(&err.to_string()),
                };
                let result = if request.external_worker {
                    self.controller.tick_external(&request.project_id)
                } else {
                    self.controller.tick(&request.project_id)
                };
                match result {
                    Ok(report) => ok(json!(report)),
                    Err(err) => bad(&err),
                }
            }
            GetBoard => {
                let project_id = crate::server::query_param(path, "project").unwrap_or_default();
                // Read-only, consistent projection (audit 1.12): one
                // snapshot from a single transaction feeds every decision
                // input. A failed read is reported as unavailable with a
                // stable message — never as an empty board and never with
                // internal storage errors.
                let snapshot =
                    match self
                        .controller
                        .board
                        .dispatch_snapshot(&project_id, None, false)
                    {
                        Ok(snapshot) => snapshot,
                        Err(err) => {
                            eprintln!("board read failed: {err}");
                            return (500, json!({"error": "Board is unavailable."}).to_string());
                        }
                    };
                let decisions: Vec<Value> = self
                    .controller
                    .dispatcher
                    .plan_read_only(&snapshot)
                    .into_iter()
                    .map(|d| match d {
                        Decision::Reserved { card_id, .. } => {
                            json!({"card_id": card_id, "decision": "reserved"})
                        }
                        Decision::Waiting { card_id, reason } => {
                            json!({"card_id": card_id, "decision": "waiting", "reason": format!("{reason:?}")})
                        }
                    })
                    .collect();
                let cards: Vec<_> = snapshot
                    .cards
                    .iter()
                    .map(|card| self.card_with_forge_wait(card))
                    .collect();
                ok(json!({"cards": cards, "decisions": decisions}))
            }
            GetBoardMeta => self.handle_board_meta(call),
            GetChecksCard => {
                let card_id = &parts[2];
                // A missing check is never reported as passed: absent rows
                // produce an empty list, not a synthetic pass.
                let checks = self
                    .controller
                    .journal
                    .recover(card_id)
                    .map_err(|err| err.to_string())
                    .and_then(|state| {
                        self.controller
                            .board
                            .contract_checks(card_id, state.checks)
                            .map_err(|err| err.to_string())
                    });
                match checks {
                    Ok(checks) => ok(json!(checks)),
                    Err(err) => bad(&err),
                }
            }
            GetStats => {
                match crate::stats::report(&self.controller, |key| query_param_text(path, key)) {
                    Ok(report) => ok(report),
                    Err(err) => bad(&err),
                }
            }
            GetTransfersStats => match self.controller.messaging.transfer_stats() {
                Ok(stats) => ok(json!(stats)),
                Err(err) => bad(&err),
            },
            GetEffectsKey => {
                let key = &parts[2];
                match self.controller.effects.get(key) {
                    Ok(Some(record)) => ok(json!(record)),
                    Ok(None) => not_found(key),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
