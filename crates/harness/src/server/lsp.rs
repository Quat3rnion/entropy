use super::*;

impl Api {
    pub(super) fn handle_lsp(
        &self,
        operation: crate::server::routes::Lsp,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Lsp::*;
        let routes::Call { parts, body, .. } = *call;
        match operation {
            GetLsp => {
                let rows = crate::lsp::installed_status(&self.controller.lsp);
                // 6.07: a faulted override read is unknown state, never "no overrides".
                match self.controller.lsp.overrides() {
                    Ok(overrides) => ok(json!({"servers": rows, "overrides": overrides})),
                    Err(err) => (500, json!({"error": err}).to_string()),
                }
            }
            PutLspLanguage => {
                let language = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let value = crate::lsp::LanguageOverride {
                    language: language.to_string(),
                    command: payload["command"].as_str().map(str::to_string),
                    enabled: payload["enabled"].as_bool().unwrap_or(true),
                };
                match self.controller.lsp.set_override(&value) {
                    Ok(()) => ok(json!(value)),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
