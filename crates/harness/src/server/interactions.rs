use super::*;

impl Api {
    pub(super) fn handle_interactions(
        &self,
        operation: crate::server::routes::Interactions,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Interactions::*;
        let routes::Call {
            parts,
            path,
            body,
            token,
            stepup,
            issued,
            private,
            ..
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
            PostRootRequests => self.handle_root(parts, body, token, stepup, issued, private),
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

    /// The operator actions on a root request. The route table allows only an
    /// Admin, or the launch proof while sign-in is off.
    fn handle_root(
        &self,
        parts: &[&str],
        body: &str,
        token: Option<&str>,
        cookie: Option<&str>,
        issued: &std::cell::RefCell<Option<String>>,
        private: bool,
    ) -> (u16, String) {
        use crate::root_access::{self, RootError};

        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Approve {
            digest: String,
            #[serde(default)]
            password: Option<String>,
            #[serde(default)]
            use_held: bool,
        }
        #[derive(serde::Deserialize, Default)]
        #[serde(deny_unknown_fields)]
        struct Decline {
            #[serde(default)]
            note: Option<String>,
        }

        let id = parts[2];
        let Some((token, principal)) = token.and_then(|token| {
            let principal = self.controller.auth.session(token).ok().flatten()?;
            Some((token, principal))
        }) else {
            return (401, json!({"error": "sign in required"}).to_string());
        };
        let operator = root_access::Operator {
            name: principal.name,
            role: principal.role,
            session: crate::auth::AuthStore::session_key(token),
            stepup: cookie.map(root_access::hash),
        };
        let actor = operator.name.clone();
        let result = match parts.get(3).copied() {
            None => {
                if !self.controller.auth.known_session(token) {
                    return (
                        403,
                        json!({"error": "Sign in again to approve a root request."}).to_string(),
                    );
                }
                // The parse error could quote the body, so it is not returned.
                let Ok(request) = serde_json::from_str::<Approve>(body) else {
                    return bad("Supply digest, and password or use_held.");
                };
                if !private && (request.password.is_some() || request.use_held) {
                    return (
                        403,
                        json!({"error": root_access::NOT_ENCRYPTED}).to_string(),
                    );
                }
                root_access::approve(
                    &self.controller,
                    id,
                    &request.digest,
                    request.password.map(zeroize::Zeroizing::new),
                    request.use_held,
                    &operator,
                    cookie,
                )
                .map(|(item, token)| {
                    *issued.borrow_mut() = token;
                    json!(item)
                })
            }
            Some("view") => root_access::view(&self.controller, id, &operator).map(|mut view| {
                view["encrypted"] = json!(private);
                view
            }),
            Some("decline") => {
                let request = if body.trim().is_empty() {
                    Decline::default()
                } else {
                    match serde_json::from_str(body) {
                        Ok(request) => request,
                        Err(_) => return bad("Supply only an optional note."),
                    }
                };
                root_access::decline(&self.controller, id, request.note.as_deref(), &actor)
                    .map(|item| json!(item))
            }
            Some("stop") => root_access::stop(&self.controller, id).map(|item| json!(item)),
            Some("forget") => {
                root_access::forget(&self.controller, id).map(|()| json!({"forgotten": true}))
            }
            _ => return not_found("not found"),
        };
        match result {
            Ok(value) => ok(value),
            Err(RootError::NotFound(error)) => not_found(&error),
            Err(RootError::Conflict(error)) => (409, json!({"error": error}).to_string()),
            Err(RootError::Invalid(error)) => bad(&error),
        }
    }
}
