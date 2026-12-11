use super::*;

impl Api {
    pub(super) fn handle_chat(
        &self,
        operation: crate::server::routes::Chat,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Chat::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetChatAttachments => {
                let session = query_param(path, "session");
                match self.controller.attachments.list(session.as_deref()) {
                    Ok(records) => ok(json!(records)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetAttachmentsId => {
                let id = &parts[2];
                match self.controller.attachments.get(id) {
                    Ok(Some(record)) => ok(json!(record)),
                    Ok(None) => not_found(id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostChatAttachments => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.attachments.attach(
                    payload["session_id"].as_str().unwrap_or("chat"),
                    payload["name"].as_str().unwrap_or(""),
                    payload["mime"]
                        .as_str()
                        .unwrap_or("application/octet-stream"),
                    payload["data"].as_str().unwrap_or(""),
                ) {
                    Ok(record) => (201, serde_json::to_string(&record).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeleteChatAttachmentsId => {
                let id = &parts[3];
                match self.controller.attachments.remove(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostChat => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let selection = match chat_selection(&payload) {
                    Ok(selection) => selection,
                    Err(err) => return bad(err),
                };
                let attachments = match self.chat_attachments(&payload) {
                    Ok(records) => records,
                    Err(err) => return bad(&err),
                };
                match self.controller.chat_with(
                    payload["project_id"].as_str().unwrap_or(""),
                    payload["session_id"].as_str(),
                    payload["input"].as_str().unwrap_or(""),
                    selection,
                    &attachments,
                    None,
                    payload["profile_id"].as_str(),
                ) {
                    Ok(response) => ok(json!(response)),
                    Err(err) => bad(&err),
                }
            }
            PostChatEditorId => {
                let id = &parts[3];
                let reply = match serde_json::from_str(body) {
                    Ok(reply) => reply,
                    Err(_) => return bad("invalid editor result"),
                };
                if self.editor_requests.answer(id, reply) {
                    ok(json!({"accepted":true}))
                } else {
                    not_found("editor request not pending or result is too large")
                }
            }
        }
    }
}
