use super::*;

impl Api {
    pub(super) fn handle_concurrency(
        &self,
        operation: crate::server::routes::Concurrency,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Concurrency::*;
        let routes::Call { parts, body, .. } = *call;
        match operation {
            GetConcurrency => match self.controller.gate.status_all() {
                Ok(rows) => ok(json!(rows)),
                Err(err) => bad(&err.to_string()),
            },
            PutConcurrencyId => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let max = match &payload["max"] {
                    Value::Null => None,
                    value => match value.as_u64() {
                        Some(max) if max <= 10_000 => Some(max),
                        _ => return bad("max must be a positive integer (0 pauses the provider)"),
                    },
                };
                let known = self
                    .controller
                    .providers
                    .get(id)
                    .map(|found| found.is_some())
                    .unwrap_or(false);
                if !known {
                    return not_found(id);
                }
                match self.controller.gate.set_limit(id, max) {
                    Ok(()) => ok(json!({"provider_id": id, "max": max})),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
