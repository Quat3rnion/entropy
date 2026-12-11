use super::*;

impl Api {
    pub(super) fn handle_mcp(
        &self,
        operation: crate::server::routes::Mcp,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Mcp::*;
        let routes::Call { parts, body, .. } = *call;
        match operation {
            GetMcp => match self
                .controller
                .extensions
                .list(None, Some(crate::extension_catalog::ExtensionKind::Mcp))
            {
                Ok(records) => ok(json!(records)),
                Err(err) => bad(&err),
            },
            PostMcpIdConnect => {
                let id = &parts[2];
                match self.controller.mcp_connect(id) {
                    Ok(probe) => ok(json!(probe)),
                    Err(err) => bad(&err),
                }
            }
            PutMcpIdAccess => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.mcp_set_access(
                    id,
                    payload["tool"].as_str().unwrap_or(""),
                    payload["access"].as_str().unwrap_or(""),
                ) {
                    Ok(record) => ok(json!(record)),
                    Err(err) => bad(&err),
                }
            }
            GetMcpIdSecret => {
                let id = &parts[2];
                match self.controller.mcp_secret_status(id) {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err),
                }
            }
            PutMcpIdSecret => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.mcp_secret_set(
                    id,
                    payload["header"].as_str().unwrap_or(""),
                    payload["value"].as_str().unwrap_or(""),
                ) {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err),
                }
            }
            PostMcpIdSecretRotate => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .mcp_secret_rotate(id, payload["value"].as_str().unwrap_or(""))
                {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err),
                }
            }
            DeleteMcpIdSecret => {
                let id = &parts[2];
                match self.controller.mcp_secret_remove(id) {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
