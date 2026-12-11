use super::*;

impl Api {
    pub(super) fn handle_model_routes(
        &self,
        operation: crate::server::routes::ModelRoutes,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::ModelRoutes::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetModelRoutes => {
                let project = query_param(path, "project");
                match self.controller.routes.list(project.as_deref()) {
                    Ok(routes) => ok(json!(routes)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostModelRoutes => {
                let route: crate::model_routing::ModelRoute = match serde_json::from_str(body) {
                    Ok(route) => route,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.routes.upsert(&route) {
                    Ok(saved) => (201, serde_json::to_string(&saved).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetModelRoutesKey => {
                let key = &parts[2];
                match self.controller.routes.get(key) {
                    Ok(Some(route)) => ok(json!(route)),
                    Ok(None) => not_found(key),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeleteModelRoutesKey => {
                let key = &parts[2];
                match self.controller.routes.delete(key) {
                    Ok(()) => ok(json!({"key": key, "deleted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
        }
    }
}
