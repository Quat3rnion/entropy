use super::*;

impl Api {
    pub(super) fn handle_session_naming(
        &self,
        operation: crate::server::routes::SessionNaming,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::SessionNaming::*;
        let c = &self.controller;
        match operation {
            GetSessionNaming => {
                let settings = c.session_naming.get();
                // The response never carries credentials or excerpts: only
                // the selected provider id, model name and aggregate naming
                // counters.
                ok(json!(
                    {"model": settings.model, "stats": c.naming_budget.report()}
                ))
            }
            PutSessionNaming => {
                let payload: Value = match serde_json::from_str(call.body) {
                    Ok(value) => value,
                    Err(_) => return bad("invalid JSON"),
                };
                let model = match payload.get("model") {
                    None | Some(Value::Null) => None,
                    Some(value) => {
                        match serde_json::from_value::<crate::session_naming::NamingModel>(
                            value.clone(),
                        ) {
                            Ok(model) => Some(model),
                            Err(_) => {
                                return bad("model must be an object with provider_id and model")
                            }
                        }
                    }
                };
                if let Some(chosen) = &model {
                    if chosen.provider_id.trim().is_empty() || chosen.model.trim().is_empty() {
                        return bad("provider_id and model must be non-empty");
                    }
                    if let Err(err) = crate::session_naming::validate_target(c, chosen) {
                        return bad(&err);
                    }
                }
                let settings = crate::session_naming::SessionNamingSettings { model };
                match c.session_naming.set(&settings) {
                    Ok(()) => ok(json!({"model": settings.model})),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
