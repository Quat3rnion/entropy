use super::*;
use crate::acp_client::{AcpAgentRecord, AcpModelsRequest, AcpPrompt};

impl Api {
    pub(super) fn handle_acp(&self, op: routes::Acp, call: &routes::Call<'_>) -> (u16, String) {
        let registry = &self.controller.acp_agents;
        let result = (|| -> Result<_, String> {
            Ok(match op {
                routes::Acp::List => ok(json!(registry.list()?)),
                routes::Acp::Put => {
                    let record: AcpAgentRecord =
                        serde_json::from_str(call.body).map_err(|e| e.to_string())?;
                    if record.name != call.parts[3] {
                        return Err("Registration name does not match the path.".into());
                    }
                    registry.put(&record)?;
                    ok(json!(record))
                }
                routes::Acp::Delete => {
                    if registry.remove(call.parts[3])? {
                        ok(json!({"deleted":true}))
                    } else {
                        not_found("Unknown ACP registration.")
                    }
                }
                routes::Acp::Prompt => {
                    let input: AcpPrompt =
                        serde_json::from_str(call.body).map_err(|e| e.to_string())?;
                    let id = self.controller.start_acp(call.parts[2], input)?;
                    (202, json!({"session_id":id}).to_string())
                }
                routes::Acp::Models => {
                    let input: AcpModelsRequest =
                        serde_json::from_str(call.body).map_err(|e| e.to_string())?;
                    ok(json!(self
                        .controller
                        .discover_acp_models(call.parts[2], input)?))
                }
            })
        })();
        result.unwrap_or_else(|e| bad(&e))
    }
}
