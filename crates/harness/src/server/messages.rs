use super::*;

impl Api {
    pub(super) fn handle_messages(
        &self,
        operation: crate::server::routes::Messages,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Messages::*;
        let routes::Call { path, body, .. } = *call;
        match operation {
            PostMessagesBroadcast => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let sender = payload["sender"].as_str().unwrap_or("operator");
                let channel = payload["channel"].as_str().unwrap_or("broadcast");
                let message = payload["body"].as_str().unwrap_or("");
                let project = payload["project"].as_str().unwrap_or("");
                let recipients: Vec<&str> = payload["recipients"]
                    .as_array()
                    .map(|values| values.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                match self.controller.messaging.broadcast(
                    sender,
                    project,
                    channel,
                    message,
                    &recipients,
                ) {
                    Ok(receipts) => ok(json!(receipts)),
                    Err(err) => bad(&err),
                }
            }
            GetMessages => self.list_messages(path, false),
            GetMessagesThreads => self.list_messages(path, true),
        }
    }
}
