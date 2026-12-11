use super::*;

impl Api {
    pub(super) fn handle_checkpoints(
        &self,
        operation: crate::server::routes::Checkpoints,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Checkpoints::*;
        let routes::Call {
            method,
            parts,
            path,
            body,
            ..
        } = *call;
        match operation {
            GetCheckpointsStats => match self.controller.checkpoints.stats() {
                Ok(stats) => ok(json!(stats)),
                Err(err) => bad(&err),
            },
            GetCheckpoints => {
                let session = query_param(path, "session");
                let card = query_param(path, "card");
                match self
                    .controller
                    .checkpoints
                    .list(session.as_deref(), card.as_deref())
                {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err),
                }
            }
            GetCheckpointsIdDiff => {
                let verb = method;
                let id = &parts[2];
                let checkpoint = match self.controller.checkpoints.get(id) {
                    Ok(Some(checkpoint)) => checkpoint,
                    Ok(None) => {
                        return (404, json!({"error": "Checkpoint not found."}).to_string())
                    }
                    Err(err) => return bad(&err),
                };
                let force = if verb == "POST" {
                    match checkpoint_force(body) {
                        Ok(force) => Some(force),
                        Err(err) => return bad(&err),
                    }
                } else {
                    None
                };
                match self.controller.checkpoint_action(&checkpoint, force) {
                    Ok(value) => ok(value),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
