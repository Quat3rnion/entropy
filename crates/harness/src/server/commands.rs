use super::*;

impl Api {
    pub(super) fn handle_commands(
        &self,
        operation: crate::server::routes::Commands,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Commands::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetCommandsCatalog => {
                if query_param(path, "project").is_some() {
                    return self.handle_commands(GetCommands, call);
                }
                ok(json!(crate::slash_commands::catalog()))
            }
            GetCommands => {
                let project = query_param_text(path, "project");
                match crate::custom_commands::list(&self.controller, project.as_deref()) {
                    Ok(commands) if parts.len() == 2 => ok(json!(commands)),
                    Ok(commands) => {
                        let name = percent_decode(parts[2]);
                        let name = name.strip_prefix('/').unwrap_or(&name);
                        match commands.iter().find(|entry| {
                            entry.source != crate::custom_commands::Source::Builtin
                                && entry.name.strip_prefix('/') == Some(name)
                        }) {
                            Some(command) => match command.body() {
                                Ok(body) => ok(json!({"name": command.name, "body": body})),
                                Err(err) => bad(&err),
                            },
                            None => not_found(name),
                        }
                    }
                    Err(err) => bad(&err),
                }
            }
            PostCommandsParse => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let input = payload["input"].as_str().unwrap_or("");
                let command = match crate::slash_commands::parse(input) {
                    Ok(command) => command,
                    Err(err) => return bad(&err),
                };
                let outcome = crate::slash_commands::evaluate(command, payload["goal"].as_str());
                ok(json!(outcome))
            }
        }
    }
}
