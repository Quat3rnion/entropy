use super::*;

impl Api {
    pub(super) fn handle_interactions(
        &self,
        operation: crate::server::routes::Interactions,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Interactions::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetInteractions => {
                use crate::interactions::{Filter, State};
                let state = match query_param(path, "state").as_deref() {
                    None | Some("pending") => Some(State::Pending),
                    Some("all") => None,
                    _ => return bad("state must be pending or all"),
                };
                match self.controller.interactions.list(Filter {
                    project: query_param_text(path, "project").as_deref(),
                    card: query_param_text(path, "card").as_deref(),
                    session: query_param_text(path, "session").as_deref(),
                    state,
                }) {
                    Ok(items) => ok(json!(items)),
                    Err(error) => bad(&error),
                }
            }
            GetInteractionsId => {
                let id = &parts[2];
                match self.controller.interactions.get(id) {
                    Ok(Some(item)) => ok(json!(item)),
                    Ok(None) => not_found("interaction not found"),
                    Err(error) => bad(&error),
                }
            }
            PostInteractionsIdAnswer => {
                let id = &parts[2];
                let action = &parts[3];
                let store = &self.controller.interactions;
                let result = match *action {
                    "decline" => store.decline(id),
                    "answer" => {
                        let payload: Value = parse_json(body);
                        let Some(answer) = payload.get("answer") else {
                            return bad("answer is required");
                        };
                        let summary = match payload.get("summary") {
                            None | Some(Value::Null) => None,
                            Some(Value::String(summary)) => Some(summary.as_str()),
                            _ => return bad("summary must be text"),
                        };
                        store.answer(id, answer.clone(), summary)
                    }
                    "secret" => {
                        let payload = parse_json(body);
                        let Some(value) = payload["value"].as_str() else {
                            return bad("secret value is required");
                        };
                        store.secret(id, value, &self.controller.secrets)
                    }
                    _ => unreachable!(),
                };
                match result {
                    Ok(item) => match self.controller.resume_interaction(&item) {
                        Ok(()) => ok(json!(item)),
                        Err(error) => bad(&error),
                    },
                    Err(error) if error == "interaction not found" => not_found(&error),
                    Err(error) if error == "interaction is not pending" => {
                        (409, json!({"error": error}).to_string())
                    }
                    Err(error) => bad(&error),
                }
            }
        }
    }
}
