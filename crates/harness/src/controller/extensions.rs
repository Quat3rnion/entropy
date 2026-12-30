use super::*;

impl Controller {
    /// Import a skills.sh skill into the catalog as an untrusted proposal.
    /// The SKILL.md body is validated and scanned; nothing is enabled.
    pub fn import_skill(
        &self,
        key: &str,
        scope: crate::extension_catalog::ExtensionScope,
    ) -> Result<crate::extension_catalog::ExtensionRecord, String> {
        let preview = self.registry.preview_skill(key)?;
        if preview.truncated {
            return Err("SKILL.md is larger than the 64 KB import limit".to_string());
        }
        crate::tools::validate_skill(&preview.content).map_err(|e| e.to_string())?;
        let name = if preview.name.is_empty() {
            key.rsplit('/').next().unwrap_or(key).to_string()
        } else {
            preview.name.clone()
        };
        self.extensions.add_catalog(
            crate::extension_catalog::ExtensionKind::Skill,
            &name,
            &format!("skills.sh:{key}"),
            scope,
            serde_json::json!({
                "instructions": preview.content,
                "files": {},
                "origin": {"registry": "skills.sh", "key": key, "url": preview.url, "sha256": preview.sha256}
            }),
        )
    }

    /// Import a registry MCP record into the catalog as an untrusted proposal.
    /// No process starts and no connection opens.
    pub fn import_mcp(
        &self,
        source: &str,
        key: &str,
        scope: crate::extension_catalog::ExtensionScope,
    ) -> Result<crate::extension_catalog::ExtensionRecord, String> {
        let entry = self
            .registry
            .get(source, key)?
            .ok_or_else(|| format!("no indexed {source} entry {key}; sync first"))?;
        let (name, origin, config) = crate::registry_index::mcp_config_from_entry(&entry)?;
        self.extensions.add_catalog(
            crate::extension_catalog::ExtensionKind::Mcp,
            &name,
            &origin,
            scope,
            config,
        )
    }

    fn mcp_record(&self, id: &str) -> Result<crate::extension_catalog::ExtensionRecord, String> {
        self.extensions
            .list(None, Some(crate::extension_catalog::ExtensionKind::Mcp))?
            .into_iter()
            .find(|record| record.id == id)
            .ok_or_else(|| format!("no MCP server {id}"))
    }

    /// Connect to a trusted MCP server, negotiate, list tools and cache them.
    /// An untrusted server is refused before any process or request starts.
    /// A stored credential binding is delivered to the exact approved endpoint;
    /// a binding that no longer matches fails closed instead of connecting.
    pub fn mcp_connect(&self, id: &str) -> Result<crate::mcp_runtime::McpProbe, String> {
        let record = self.mcp_record(id)?;
        if !record.trusted || record.installed_at.is_none() {
            return Err(
                "this MCP server is not trusted yet; review it and trust it before connecting"
                    .to_string(),
            );
        }
        let credential =
            crate::mcp_secrets::resolve_delivery(&self.secrets, &record)?.into_credential();
        let probe = crate::mcp_runtime::probe(&record.config, credential.as_ref());
        if probe.ok {
            let mut config = record.config.clone();
            config["tools"] = serde_json::json!(probe.tools);
            config["tested_at"] = serde_json::json!(chrono::Utc::now().to_rfc3339());
            config["server_name"] = serde_json::json!(probe.server_name);
            self.extensions.set_config(id, config)?;
        }
        Ok(probe)
    }

    /// Operator classification of one discovered tool. Only `read_only` tools
    /// are callable by agents; everything else stays blocked.
    pub fn mcp_set_access(
        &self,
        id: &str,
        tool: &str,
        access: &str,
    ) -> Result<crate::extension_catalog::ExtensionRecord, String> {
        if !matches!(access, "read_only" | "blocked") {
            return Err("access must be read_only or blocked".to_string());
        }
        let record = self.mcp_record(id)?;
        let known = record.config["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|item| item["name"].as_str() == Some(tool)));
        if !known {
            return Err(format!(
                "tool '{tool}' has not been discovered; connect first"
            ));
        }
        let mut config = record.config.clone();
        if !config["access"].is_object() {
            config["access"] = serde_json::json!({});
        }
        config["access"][tool] = serde_json::json!(access);
        self.extensions.set_config(id, config)
    }

    /// Presence and identity of the stored credential binding for one MCP
    /// server. Never reads the secret back.
    pub fn mcp_secret_status(
        &self,
        id: &str,
    ) -> Result<crate::mcp_secrets::McpBindingStatus, String> {
        let record = self.mcp_record(id)?;
        crate::mcp_secrets::binding_status(&self.secrets, &record)
    }

    /// Store an encrypted credential binding for a trusted MCP server. No
    /// connection and no HTTP happen here; the binding is delivered only by
    /// a later call or connect to the exact approved endpoint.
    pub fn mcp_secret_set(
        &self,
        id: &str,
        header: &str,
        value: &str,
    ) -> Result<crate::mcp_secrets::McpBindingStatus, String> {
        let record = self.mcp_record(id)?;
        crate::mcp_secrets::set_binding(&self.secrets, &record, header, value)
    }

    /// Replace the stored value of an active binding. The trust identity is
    /// immutable; a retargeted record keeps its old binding out of service.
    pub fn mcp_secret_rotate(
        &self,
        id: &str,
        value: &str,
    ) -> Result<crate::mcp_secrets::McpBindingStatus, String> {
        let record = self.mcp_record(id)?;
        crate::mcp_secrets::rotate_binding(&self.secrets, &record, value)
    }

    /// Remove a binding as a tombstone: delivery and host-environment fallback
    /// both stop until a new binding is set.
    pub fn mcp_secret_remove(
        &self,
        id: &str,
    ) -> Result<crate::mcp_secrets::McpBindingStatus, String> {
        let record = self.mcp_record(id)?;
        crate::mcp_secrets::remove_binding(&self.secrets, &record)
    }

    /// Enabled, trusted skills visible to a project, project scope last so a
    /// project can refine a user skill.
    pub fn active_skills(
        &self,
        project_id: &str,
    ) -> Vec<crate::extension_catalog::ExtensionRecord> {
        let mut out = Vec::new();
        for scope in ["user", project_id] {
            if scope.is_empty() {
                continue;
            }
            for record in self
                .extensions
                .list(
                    Some(scope),
                    Some(crate::extension_catalog::ExtensionKind::Skill),
                )
                .unwrap_or_default()
            {
                if record.trusted
                    && record.status == crate::extension_catalog::ExtensionStatus::Enabled
                {
                    out.push(record);
                }
            }
        }
        out
    }
}
