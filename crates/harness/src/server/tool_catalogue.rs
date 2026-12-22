use crate::controller::Controller;
use crate::extension_catalog::{ExtensionKind, ExtensionScope, ExtensionStatus};
use crate::provider_capabilities::{capable_providers, Capability};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// An inventory, not a permission decision for particular arguments.
/// MCP names identify resources of `mcp`, not additional dispatch names.
pub(crate) fn catalogue(
    c: &Controller,
    project: Option<&str>,
    profile: Option<&str>,
) -> Result<Value, String> {
    let settings = project
        .map(|id| c.board.project_settings(id))
        .transpose()
        .map_err(|e| e.to_string())?;
    let profile = profile
        .map(|id| c.active_profile(project.ok_or("Select a project for this profile.")?, id))
        .transpose()?;
    let network = settings.as_ref().is_none_or(|s| !s.network_forbidden());
    let network_tools: BTreeSet<_> = crate::tools::Builtin::all()
        .into_iter()
        .filter(|builtin| builtin.needs_network())
        .map(crate::tools::Builtin::name)
        .collect();
    let available = |name: &str| {
        c.platform.allows_tool(name)
            && crate::profiles::memory_tool_available(profile.as_ref(), name)
            && (!crate::working_context::is_tool(name)
                || crate::profiles::self_managed_context(profile.as_ref()))
            && profile.as_ref().is_none_or(|p| p.tool_available(name))
            && (network || !network_tools.contains(name))
    };
    let mut tools = Vec::new();
    for mut schema in crate::tools::schemas().into_iter().chain(
        crate::editor_chat::TOOLS
            .into_iter()
            .filter_map(crate::tools::schema)
            .chain(std::iter::once(crate::goals::heartbeat_tool_schema()))
            .chain(crate::agent_change_tool::TOOLS.map(crate::agent_change_tool::schema))
            .chain(
                crate::sandbox_install::available(c.platform).then(crate::sandbox_install::schema),
            )
            .chain(crate::extension_change_tool::TOOLS.map(crate::extension_change_tool::schema)),
    ) {
        let name = schema["name"].as_str().unwrap_or_default();
        if available(name) && !Capability::ALL.iter().any(|cap| cap.tool_name() == name) {
            schema["source"] = json!({"kind":"builtin"});
            tools.push(schema);
        }
    }
    let mut plugins: BTreeMap<String, Value> = BTreeMap::new();
    for reg in c
        .plugins
        .tool_registrations(project)
        .map_err(|e| e.to_string())?
    {
        if !available(&reg.dispatch_name()) {
            continue;
        }
        if !plugins.contains_key(&reg.plugin_id) {
            if let Some(record) = c.plugins.get(&reg.plugin_id).map_err(|e| e.to_string())? {
                if let Some(package) = record.package {
                    plugins.insert(reg.plugin_id.clone(), json!({
                        "kind":"plugin", "id":reg.plugin_id, "label":record.manifest.name, "runtime":package.runtime
                    }));
                }
            }
        }
        if let Some(source) = plugins.get(&reg.plugin_id) {
            let mut schema = reg.tool_schema();
            schema["source"] = source.clone();
            tools.push(schema);
        }
    }
    if available("mcp") {
        let mut names = BTreeSet::new();
        for server in c.extensions.list(None, Some(ExtensionKind::Mcp))? {
            let in_scope = match &server.scope {
                ExtensionScope::User => true,
                ExtensionScope::Project(id) => project == Some(id),
            };
            if !in_scope
                || !server.trusted
                || server.status != ExtensionStatus::Enabled
                || !names.insert(server.name.clone())
            {
                continue;
            }
            let Some(access) = server.config["access"].as_object() else {
                continue;
            };
            for (name, _) in access
                .iter()
                .filter(|(_, value)| value.as_str() == Some("read_only"))
            {
                let info = server.config["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|row| row["name"] == *name);
                tools.push(json!({
                    "name":name,
                    "description":info.and_then(|row| row["description"].as_str()).unwrap_or_default(),
                    "input_schema":info.map(|row| &row["inputSchema"]).filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({})),
                    "source":{"kind":"mcp", "id":server.id, "label":server.name},
                }));
            }
        }
    }
    for capability in Capability::ALL {
        let name = capability.tool_name();
        if !available(name) {
            continue;
        }
        for provider in capable_providers(&c.providers, capability)?
            .into_iter()
            .filter(|p| {
                capability.supported_by(p.protocol)
                    && !matches!(p.auth, crate::provider_config::AuthSource::None)
            })
        {
            if let Some(mut schema) = crate::tools::schema(name) {
                schema["source"] =
                    json!({"kind":"capability", "id":provider.id, "label":provider.name});
                tools.push(schema);
            }
        }
    }
    Ok(json!(tools))
}
