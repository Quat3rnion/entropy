use super::*;

impl Api {
    pub(super) fn handle_tools(
        &self,
        operation: crate::server::routes::Tools,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Tools::*;
        let routes::Call { path, .. } = *call;
        match operation {
            GetToolsCatalogue => {
                let project = query_param_text(path, "project");
                let profile = query_param_text(path, "profile");
                tool_catalogue::catalogue(&self.controller, project.as_deref(), profile.as_deref())
                    .map_or_else(|err| bad(&err), ok)
            }
            GetTools => {
                if self.controller.on_phone() {
                    return ok(json!(crate::tools::ToolRegistry::for_platform(
                        self.controller.platform
                    )
                    .names()
                    .into_iter()
                    .filter(|name| !crate::working_context::is_tool(name))
                    .filter_map(crate::tools::schema)
                    .collect::<Vec<_>>()));
                }
                let project = query_param(path, "project");
                let mut tools = crate::tools::schemas();
                tools.retain(|schema| {
                    !schema["name"]
                        .as_str()
                        .is_some_and(crate::working_context::is_tool)
                });
                match self
                    .controller
                    .plugins
                    .tool_registrations(project.as_deref())
                {
                    Ok(registrations) => tools.extend(
                        registrations
                            .iter()
                            .map(crate::plugin_api::PluginRegistration::tool_schema),
                    ),
                    Err(err) => return bad(&err.to_string()),
                }
                ok(json!(tools))
            }
        }
    }
}
