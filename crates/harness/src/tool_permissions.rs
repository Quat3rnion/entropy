//! Per-agent tool policy and durable approval requests.

use crate::auth::Role;
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, types::Type, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use std::time::Instant;
use uuid::Uuid;

const APPROVAL_COLUMNS: &str =
    "id, agent, tool, arguments_hash, state, created_at, project, session, scope_key, resources, once_only, proposal";

/// True when a tool's approval binds to an exact reviewed preview: an
/// approval without that preview's hash cannot approve it. CLI clients use
/// this to route such asks to the Control Center instead of offering an
/// unusable "Allow once".
pub fn requires_approval_preview(tool: &str) -> bool {
    crate::agent_change_tool::is_tool(tool)
        || crate::extension_change_tool::is_tool(tool)
        || tool == crate::sandbox_install::NAME
}

pub(crate) fn requires_signed_in_operator(tool: &str) -> bool {
    crate::agent_change_tool::exact_approval(tool)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolPermission {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolRule {
    Legacy(LegacyRule),
    Ordered(OrderedRule),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyRule {
    pub pattern: String,
    pub permission: ToolPermission,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderedRule {
    pub tool: String,
    pub permission: ToolPermission,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub literal: bool,
    #[serde(flatten)]
    pub resource: PermissionResource,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionResource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(
        flatten,
        default,
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    extra: std::collections::BTreeMap<String, Value>,
}

impl ToolRule {
    pub fn legacy(pattern: impl Into<String>, permission: ToolPermission) -> Self {
        Self::Legacy(LegacyRule {
            pattern: pattern.into(),
            permission,
        })
    }

    fn agent_change_permission(
        &self,
        project: &str,
        tool: &str,
        resource: Option<&PermissionResource>,
    ) -> Option<ToolPermission> {
        match self {
            Self::Ordered(rule)
                if rule.tool == tool
                    && rule.project.as_deref() == Some(project)
                    && resource.is_none_or(|r| rule.resource.matches(r, rule.literal, None)) =>
            {
                Some(rule.permission)
            }
            _ => None,
        }
    }
}

impl PermissionResource {
    fn fields(&self) -> [Option<&str>; 7] {
        [
            self.path.as_deref(),
            self.command.as_deref(),
            self.host.as_deref(),
            self.server.as_deref(),
            self.name.as_deref(),
            self.skill.as_deref(),
            self.agent.as_deref(),
        ]
    }

    fn matches(&self, value: &Self, literal: bool, normalized_command: Option<&str>) -> bool {
        self.fields()
            .into_iter()
            .zip(value.fields())
            .enumerate()
            .all(|(i, (pattern, value))| {
                pattern.is_none_or(|pattern| {
                    value.is_some_and(|value| {
                        if literal {
                            pattern == value
                        } else if i == 2 {
                            wildcard(&pattern.to_ascii_lowercase(), &value.to_ascii_lowercase())
                        } else {
                            let matches = |value| {
                                wildcard(pattern, value)
                                    || (i == 1
                                        && pattern
                                            .strip_suffix(" *")
                                            .is_some_and(|p| wildcard(p, value)))
                            };
                            matches(value) || (i == 1 && normalized_command.is_some_and(matches))
                        }
                    })
                })
            })
    }

    fn is_empty(&self) -> bool {
        self.fields().iter().all(Option::is_none)
    }

    /// True when a remembered approval can be bound to this resource. A
    /// resource runner must name the command: its own name covers any command.
    fn can_be_remembered(&self, tool: &str) -> bool {
        !self.is_empty() && (tool != "resource_run" || self.command.is_some())
    }
}

/// Whole-value wildcards: '*' crosses path separators; '?' is one character.
fn wildcard(pattern: &str, value: &str) -> bool {
    let p: Vec<_> = pattern.chars().collect();
    let v: Vec<_> = value.chars().collect();
    let (mut pi, mut vi, mut retry) = (0, 0, None);
    while vi < v.len() {
        match p.get(pi) {
            Some('*') => {
                pi += 1;
                retry = Some((pi, vi));
            }
            Some(c) if *c == '?' || *c == v[vi] => {
                pi += 1;
                vi += 1;
            }
            _ => match retry {
                Some((next, consumed)) => {
                    pi = next;
                    vi = consumed + 1;
                    retry = Some((next, vi));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

impl LegacyRule {
    fn matches(&self, tool: &str) -> bool {
        self.pattern
            .strip_suffix('*')
            .map_or(self.pattern == tool, |prefix| tool.starts_with(prefix))
    }
}

impl OrderedRule {
    /// A saved grant of a shape that can no longer be remembered.
    fn is_stale_grant(&self) -> bool {
        self.literal
            && self.permission == ToolPermission::Allow
            && self.resource.name.is_some()
            && !self.resource.can_be_remembered(&self.tool)
    }

    fn matches_tool(&self, project: Option<&str>, tool: &str) -> bool {
        (self.project.is_none() || self.project.as_deref() == project)
            && if self.literal {
                self.tool == tool
            } else {
                wildcard(&self.tool, tool)
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSet {
    pub default: ToolPermission,
    pub rules: Vec<ToolRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<RuleOrder>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StoredPolicy {
    generation: Option<String>,
    policy: PermissionSet,
}

impl StoredPolicy {
    pub(crate) fn preview(&self) -> Value {
        serde_json::json!({"saved":self.generation.is_some(), "policy":self.policy})
    }

    pub(crate) fn revision(&self, definition_generation: &str) -> String {
        let snapshot = serde_json::json!([definition_generation, self.generation, self.policy]);
        crate::types::revision_of(snapshot.to_string().as_bytes())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOrder {
    Legacy,
    LastMatch,
}

impl PermissionSet {
    pub(crate) fn literal_command_grant(
        &self,
        project: Option<&str>,
        tool: &str,
        resource: &PermissionResource,
    ) -> bool {
        resource.name.is_some() && resource.command.is_some() && self.rules.iter().any(|rule| matches!(rule,
            ToolRule::Ordered(rule) if rule.literal && rule.tool == tool && rule.project.as_deref() == project
            && rule.permission == ToolPermission::Allow && rule.resource == *resource))
    }

    /// Whole-checkout reads cannot be checked against path-scoped rules for
    /// reading files or for the tool itself.
    pub(crate) fn has_path_limits(&self, project: Option<&str>, tool: &str) -> bool {
        self.rules.iter().any(|rule| {
            matches!(rule, ToolRule::Ordered(rule) if rule.resource.path.is_some()
                && (rule.matches_tool(project, "read") || rule.matches_tool(project, tool)))
        })
    }

    fn dir_has_path_limits(&self, project: Option<&str>, tool: &str, dir: &str) -> bool {
        let dir = dir.trim_end_matches('/');
        let prefix = format!("{dir}/");
        self.rules.iter().any(|rule| {
            let ToolRule::Ordered(rule) = rule else {
                return false;
            };
            if !(rule.matches_tool(project, "read") || rule.matches_tool(project, tool)) {
                return false;
            }
            let Some(pattern) = rule.resource.path.as_deref() else {
                return false;
            };
            if rule.literal {
                return pattern == dir || pattern.starts_with(&prefix);
            }
            match pattern.find(['*', '?']) {
                Some(idx) => {
                    let lit = &pattern[..idx];
                    lit.starts_with(&prefix) || prefix.starts_with(lit)
                }
                None => pattern == dir || pattern.starts_with(&prefix),
            }
        })
    }

    fn read_path_permission(
        &self,
        project: Option<&str>,
        resource: &PermissionResource,
    ) -> Option<ToolPermission> {
        if self.order() != RuleOrder::LastMatch {
            return None;
        }
        self.rules.iter().rev().find_map(|rule| match rule {
            ToolRule::Ordered(r)
                if !r.is_stale_grant()
                    && r.resource.path.is_some()
                    && r.matches_tool(project, "read")
                    && r.resource.matches(resource, r.literal, None) =>
            {
                Some(r.permission)
            }
            _ => None,
        })
    }

    pub fn new(default: ToolPermission) -> Self {
        Self {
            default,
            rules: Vec::new(),
            order: Some(RuleOrder::LastMatch),
        }
    }

    pub fn order(&self) -> RuleOrder {
        self.order.unwrap_or_else(|| {
            if self
                .rules
                .iter()
                .all(|rule| matches!(rule, ToolRule::Legacy(_)))
                && !self.rules.is_empty()
            {
                RuleOrder::Legacy
            } else {
                RuleOrder::LastMatch
            }
        })
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        for (i, rule) in self.rules.iter().enumerate() {
            if let ToolRule::Ordered(rule) = rule {
                if self.order() == RuleOrder::Legacy
                    || rule.tool.is_empty()
                    || rule.tool.chars().any(char::is_whitespace)
                    || !rule.resource.extra.is_empty()
                    || rule.project.as_deref() == Some("")
                    || rule
                        .resource
                        .fields()
                        .into_iter()
                        .flatten()
                        .any(|value| value.trim().is_empty())
                {
                    return Err(format!(
                        "invalid tool or resource matcher on rule {}",
                        i + 1
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn evaluate(&self, tool: &str) -> ToolPermission {
        self.evaluate_resource(None, tool, &PermissionResource::default(), None)
    }

    /// Old sets use exact/prefix priority. In ordered sets all matching rules
    /// compete in their stored order, regardless of the spelling of the key.
    fn evaluate_resource(
        &self,
        project: Option<&str>,
        tool: &str,
        resource: &PermissionResource,
        normalized_command: Option<&str>,
    ) -> ToolPermission {
        self.matching_permission(project, tool, resource, normalized_command)
            .unwrap_or(self.default)
    }

    pub(crate) fn matching_permission(
        &self,
        project: Option<&str>,
        tool: &str,
        resource: &PermissionResource,
        normalized_command: Option<&str>,
    ) -> Option<ToolPermission> {
        let ordered = |rule: &ToolRule| {
            matches!(rule, ToolRule::Ordered(r)
            if !r.is_stale_grant()
                && r.matches_tool(project, tool)
                && r.resource.matches(resource, r.literal, normalized_command))
        };
        if self.order() == RuleOrder::LastMatch {
            return self.rules.iter().rev().find_map(|rule| match rule {
                ToolRule::Legacy(r) if r.matches(tool) => Some(r.permission),
                ToolRule::Ordered(r) if ordered(rule) => Some(r.permission),
                _ => None,
            });
        }
        let mut best_prefix = None;
        for rule in &self.rules {
            let ToolRule::Legacy(rule) = rule else {
                continue;
            };
            if let Some(prefix) = rule.pattern.strip_suffix('*') {
                if tool.starts_with(prefix) && best_prefix.is_none_or(|(len, _)| prefix.len() > len)
                {
                    best_prefix = Some((prefix.len(), rule.permission));
                }
            } else if rule.pattern == tool {
                return Some(rule.permission);
            }
        }
        best_prefix.map(|(_, permission)| permission)
    }

    /// A resource exception can make a tool usable despite an otherwise
    /// denied default. The advertised schema is not an authorization check.
    pub(crate) fn advertises(&self, project: &str, tool: &str) -> bool {
        self.evaluate_resource(Some(project), tool, &PermissionResource::default(), None)
            != ToolPermission::Deny
            || self.rules.iter().any(|rule| {
                matches!(rule, ToolRule::Ordered(r)
                if r.permission != ToolPermission::Deny && r.matches_tool(Some(project), tool))
            })
    }

    /// The effective policy can still deny the call; only an explicit rule
    /// can make a project agent eligible to request an agent change.
    pub(crate) fn explicitly_allows_agent_change(
        &self,
        project: &str,
        tool: &str,
        resource: &PermissionResource,
    ) -> bool {
        let matching =
            |rule: &ToolRule| rule.agent_change_permission(project, tool, Some(resource));
        self.order() == RuleOrder::LastMatch
            && self.rules.iter().rev().find_map(matching) == Some(ToolPermission::Allow)
    }

    pub(crate) fn advertises_agent_change(&self, project: &str, tool: &str) -> bool {
        self.order() == RuleOrder::LastMatch
            && self.rules.iter().any(|rule| {
                rule.agent_change_permission(project, tool, None) == Some(ToolPermission::Allow)
            })
    }

    /// A recipe-level permission applies to every resource. Accept it only
    /// when it is no wider than any possible applicable project decision.
    pub(crate) fn accepts_ceiling(
        &self,
        project: &str,
        tool: &str,
        ceiling: ToolPermission,
    ) -> bool {
        fn rank(permission: ToolPermission) -> u8 {
            match permission {
                ToolPermission::Deny => 0,
                ToolPermission::Ask => 1,
                ToolPermission::Allow => 2,
            }
        }
        let required = rank(ceiling);
        rank(self.evaluate_resource(Some(project), tool, &PermissionResource::default(), None))
            >= required
            && !self.rules.iter().any(|rule| {
                matches!(rule, ToolRule::Ordered(r) if r.matches_tool(Some(project), tool)
                    && !r.resource.is_empty() && rank(r.permission) < required)
            })
    }

    pub(crate) fn has_deny_command_matcher(&self, project: Option<&str>, tool: &str) -> bool {
        self.rules.iter().any(|rule| {
            matches!(rule, ToolRule::Ordered(r)
            if r.resource.command.is_some()
                && r.permission == ToolPermission::Deny
                && r.matches_tool(project, tool))
        })
    }

    pub(crate) fn has_ask_command_matcher(&self, project: Option<&str>, tool: &str) -> bool {
        self.rules.iter().any(|rule| {
            matches!(rule, ToolRule::Ordered(r)
            if r.resource.command.is_some()
                && r.permission == ToolPermission::Ask
                && r.matches_tool(project, tool))
        })
    }

    /// Preserve effective priority before adding the first ordered rule to a
    /// legacy set. We reverse first, then stable-sort from weakest to strongest.
    fn use_ordered_rules(&mut self) {
        if self.order() == RuleOrder::Legacy {
            self.rules.reverse();
            self.rules.sort_by_key(|rule| match rule {
                ToolRule::Legacy(rule) => {
                    rule.pattern.strip_suffix('*').map_or(usize::MAX, str::len)
                }
                ToolRule::Ordered(_) => usize::MAX,
            });
        }
        self.order = Some(RuleOrder::LastMatch);
    }
}

/// Resource check for one invocation. Multiple shell parts are independent:
/// any Deny blocks the call; every Ask must have an operator grant.
#[derive(Debug)]
pub(crate) struct ToolCheck {
    pub resources: Vec<PermissionResource>,
    pub denied: bool,
    pub(crate) ask: Vec<PermissionResource>,
}

impl ToolCheck {
    pub(crate) fn evaluate(
        set: &PermissionSet,
        name: &str,
        args: &Value,
        ctx: &crate::tools::ToolContext<'_>,
    ) -> Result<Self, String> {
        let project = ctx.services.project.as_deref();
        let is_grep_artifact = name == "grep"
            && args["glob"]
                .as_str()
                .is_some_and(|path| path.trim().starts_with(crate::grep::PREFIX));
        if (matches!(name, "repo_map" | "glob" | "symbol_navigation")
            || (name == "grep" && !is_grep_artifact))
            && set.has_path_limits(project, name)
        {
            return Ok(Self {
                resources: vec![PermissionResource::default()],
                denied: true,
                ask: vec![],
            });
        }
        let arg = |key: &str| {
            args[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let diagnostics_path = args["path"].as_str().filter(|s| !s.trim().is_empty());
        let custom_command = args["command"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        // The tool refuses without a manifest and runs nothing: ask nothing.
        let no_default = match name {
            "tests" => custom_command.is_none(),
            "diagnostics" => diagnostics_path.is_none() && custom_command.is_none(),
            _ => false,
        } && !ctx.root.join("Cargo.toml").is_file();
        if no_default {
            return Ok(Self {
                resources: vec![PermissionResource::default()],
                denied: false,
                ask: vec![],
            });
        }
        let mut resource = PermissionResource::default();
        if name == "resource_run" {
            resource.name = args["resource"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map(|name| {
                    format!(
                        "{name}:{}",
                        if args["exclusive"] == true {
                            "exclusive"
                        } else {
                            "shared"
                        }
                    )
                });
        }
        let commands = match name {
            "managed_shell" | "resource_run" => arg("command"),
            "tests" => custom_command.or_else(|| Some("cargo test --quiet".into())),
            "diagnostics" if diagnostics_path.is_none() => {
                custom_command.or_else(|| Some("cargo check --quiet".into()))
            }
            _ => None,
        };
        let mut normalized = Vec::new();
        let mut unparseable_ask = false;
        let resources = if let Some(command) = commands {
            match split_commands(&command) {
                Ok(parts) => parts
                    .into_iter()
                    .map(|(command, canonical)| {
                        normalized.push(canonical);
                        PermissionResource {
                            command: Some(command),
                            ..resource.clone()
                        }
                    })
                    .collect(),
                Err(err) if set.has_deny_command_matcher(project, name) => return Err(err),
                // Keep complex commands under legacy policy, but do not
                // let them produce reusable grants for unanalyzed actions
                // or bypass an Ask command matcher under an Allow default.
                Err(_) => {
                    unparseable_ask = set.has_ask_command_matcher(project, name);
                    vec![resource]
                }
            }
        } else if name == "delegate" {
            let children = args["children"]
                .as_array()
                .ok_or("expected child card assignments")?;
            if !(1..=12).contains(&children.len()) {
                return Err("expected 1 to 12 child card assignments".into());
            }
            let mut resources = Vec::new();
            for child in children {
                let resource = PermissionResource {
                    agent: Some(child["owner"].as_str().ok_or("missing child owner")?.into()),
                    ..Default::default()
                };
                match child["files"].as_array().filter(|files| !files.is_empty()) {
                    Some(files) if files.len() <= 128 => {
                        for file in files {
                            let path = normalized_path(
                                &ctx.root,
                                file.as_str().ok_or("invalid file claim")?,
                            )?;
                            resources.push(PermissionResource {
                                path: Some(path),
                                ..resource.clone()
                            });
                        }
                    }
                    Some(_) => return Err("too many file claims".into()),
                    None => resources.push(resource),
                }
            }
            resources
        } else if name == "ast" {
            match args.get("paths") {
                None | Some(Value::Null) => {
                    if set.has_path_limits(project, "ast") {
                        return Ok(Self {
                            resources: vec![PermissionResource::default()],
                            denied: true,
                            ask: vec![],
                        });
                    }
                    vec![resource]
                }
                Some(value) => {
                    let array = value
                        .as_array()
                        .ok_or("paths must be an array of strings")?;
                    if array.is_empty() {
                        return Err("paths cannot be empty".into());
                    }
                    let mut resources = Vec::with_capacity(array.len());
                    for item in array {
                        let raw = item.as_str().ok_or("paths entries must be strings")?;
                        if raw == "." {
                            if set.has_path_limits(project, "ast") {
                                return Ok(Self {
                                    resources: vec![PermissionResource::default()],
                                    denied: true,
                                    ask: vec![],
                                });
                            }
                            resources.push(PermissionResource::default());
                            continue;
                        }
                        let path = normalized_path(&ctx.root, raw)?;
                        if ctx.root.join(&path).is_dir()
                            && set.dir_has_path_limits(project, "ast", &path)
                        {
                            return Ok(Self {
                                resources: vec![PermissionResource {
                                    path: Some(path),
                                    ..Default::default()
                                }],
                                denied: true,
                                ask: vec![],
                            });
                        }
                        resources.push(PermissionResource {
                            path: Some(path),
                            ..Default::default()
                        });
                    }
                    resources
                }
            }
        } else {
            match name {
                tool if requires_signed_in_operator(tool) => resource.agent = arg("name"),
                "board_move_card" => resource.name = arg("status"),
                "board_ready_card" | "board_archive_card" => resource.name = arg("card_id"),
                "editor_read" | "editor_write" => {
                    resource.path = Some(crate::editor_chat::relative_path(
                        args["path"]
                            .as_str()
                            .ok_or("a relative editor path is required")?,
                    )?);
                }
                "read" | "attributed_edit" | "diagnostics" | "provider_image_edit" => {
                    let field = if name == "provider_image_edit" {
                        "image_path"
                    } else {
                        "path"
                    };
                    if let Some(path) = arg(field) {
                        resource.path =
                            Some(if name == "read" && path.starts_with(crate::grep::PREFIX) {
                                crate::grep::artifact_name(&path)
                                    .ok_or("invalid grep result path")?;
                                path
                            } else {
                                normalized_path(&ctx.root, &path)?
                            });
                    }
                }
                "grep"
                    if args["glob"]
                        .as_str()
                        .is_some_and(|path| path.trim().starts_with(crate::grep::PREFIX)) =>
                {
                    let path = args["glob"].as_str().expect("artifact glob").trim();
                    crate::grep::artifact_name(path).ok_or("invalid grep result path")?;
                    resource.path = Some(path.to_owned());
                }
                "browser" if args["action"] == "open" => {
                    resource.host = arg("url").as_deref().and_then(host)
                }
                "web_fetch" => resource.host = arg("url").as_deref().and_then(host),
                "docs_add" if args["source"]["kind"] == "website" => {
                    resource.host = args["source"]["url"].as_str().and_then(host);
                }
                "forge_status" | "forge_wait" => {
                    resource.host = Some(crate::forge_wait::permission_host(ctx, args)?);
                }
                "web_lookup" | "provider_web_search" => {
                    if let Some(store) = ctx.services.providers {
                        let preferred = (name == "provider_web_search")
                            .then(|| arg("provider_id"))
                            .flatten();
                        let provider = crate::provider_capabilities::pick_provider(
                            store,
                            crate::provider_capabilities::Capability::Search,
                            preferred.as_deref(),
                        )
                        .ok()
                        .or_else(|| {
                            preferred
                                .as_deref()
                                .and_then(|id| store.get(id).ok().flatten())
                        });
                        resource.host = provider
                            .as_ref()
                            .and_then(crate::provider_capabilities::effective_endpoint)
                            .and_then(host);
                    }
                }
                "web_search" => {
                    if let Some(record) = ctx
                        .services
                        .plugins
                        .as_ref()
                        .map(|store| store.get(crate::web_search::bundled::ID))
                        .transpose()
                        .map_err(|err| err.to_string())?
                        .flatten()
                    {
                        resource.host =
                            match record.config["provider"].as_str().unwrap_or("searxng") {
                                "searxng" => record.config["base_url"].as_str().and_then(host),
                                "brave" => Some("api.search.brave.com".into()),
                                "tavily" => Some("api.tavily.com".into()),
                                _ => None,
                            };
                    }
                }
                "mcp" if args["action"] == "call" => {
                    resource.server = arg("server");
                    resource.name = arg("tool");
                }
                "skill_view" => resource.skill = arg("name"),
                _ => {}
            }
            vec![resource]
        };
        let mut check = Self {
            resources,
            denied: false,
            ask: Vec::new(),
        };
        for (i, resource) in check.resources.iter().enumerate() {
            let mut decision = set.evaluate_resource(
                project,
                name,
                resource,
                normalized.get(i).map(String::as_str),
            );
            if name == "ast" && resource.path.is_some() {
                if let Some(read_decision) = set.read_path_permission(project, resource) {
                    decision = match (decision, read_decision) {
                        (ToolPermission::Deny, _) | (_, ToolPermission::Deny) => {
                            ToolPermission::Deny
                        }
                        (ToolPermission::Ask, _) | (_, ToolPermission::Ask) => ToolPermission::Ask,
                        (ToolPermission::Allow, ToolPermission::Allow) => ToolPermission::Allow,
                    };
                }
            }
            if unparseable_ask && decision == ToolPermission::Allow {
                decision = ToolPermission::Ask;
            }
            match decision {
                ToolPermission::Deny => check.denied = true,
                ToolPermission::Ask => check.ask.push(resource.clone()),
                ToolPermission::Allow => {}
            }
        }
        Ok(check)
    }
}

pub(crate) fn host(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    match url.scheme() {
        "http" | "https" => Some(url.host_str()?.trim_end_matches('.').to_ascii_lowercase()),
        _ => None,
    }
}

fn normalized_path(root: &Path, original: &str) -> Result<String, String> {
    let path = Path::new(original);
    if path.is_absolute()
        || original.contains(['\\', '\0'])
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::Prefix(_)))
    {
        return Err("expected a project-relative path without parent components".into());
    }
    let root = root.canonicalize().map_err(|err| err.to_string())?;
    let mut resolved = root.clone();
    for part in path.components() {
        if let Component::Normal(part) = part {
            resolved.push(part);
            match std::fs::symlink_metadata(&resolved) {
                Ok(_) => resolved = resolved.canonicalize().map_err(|err| err.to_string())?,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.to_string()),
            }
            if !resolved.starts_with(&root) {
                return Err("path resolves outside the project".into());
            }
        }
    }
    resolved
        .strip_prefix(&root)
        .ok()
        .and_then(Path::to_str)
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "invalid project-relative path".into())
}

fn split_commands(input: &str) -> Result<Vec<(String, String)>, String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut gap = false;
    let mut chars = input.char_indices().peekable();
    let mut start = 0;
    let unsupported = || "command syntax is not supported by resource rules".to_string();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if q == '\"' && matches!(c, '$' | '`' | '\\') {
                return Err(unsupported());
            } else {
                current.push(c);
            }
        } else {
            match c {
                ';' | '|' | '&' | '\n' => {
                    let mut end = i;
                    if matches!(c, '|' | '&') && chars.peek().is_some_and(|(_, next)| *next == c) {
                        end = chars.next().expect("matched separator").0;
                    } else if c == '&' {
                        return Err(unsupported());
                    }
                    if !current.is_empty() {
                        parts.push((
                            input[start..i].trim().to_string(),
                            std::mem::take(&mut current),
                        ));
                    } else if c != '\n' {
                        return Err(unsupported());
                    }
                    gap = false;
                    start = end + 1;
                }
                ' ' | '\t' => gap = !current.is_empty(),
                '$' | '`' | '\\' | '(' | ')' | '<' | '>' | '#' => return Err(unsupported()),
                c => {
                    if gap {
                        current.push(' ');
                        gap = false;
                    }
                    if matches!(c, '\'' | '"') {
                        quote = Some(c);
                    } else {
                        current.push(c);
                    }
                }
            }
        }
    }
    if quote.is_some() || (parts.is_empty() && current.is_empty()) {
        return Err(unsupported());
    }
    if !current.is_empty() {
        parts.push((input[start..].trim().to_string(), current));
    }
    // A segment starting with shell control syntax is not a simple command.
    // It could otherwise hide a command behind a token such as `then` or `!`.
    if parts.iter().any(|(_, canonical)| {
        let first = canonical.split(' ').next().unwrap_or_default();
        first.contains(['=', '*', '?', '['])
            || matches!(
                first,
                "!" | "{"
                    | "}"
                    | "if"
                    | "then"
                    | "elif"
                    | "else"
                    | "fi"
                    | "case"
                    | "esac"
                    | "for"
                    | "while"
                    | "until"
                    | "do"
                    | "done"
                    | "eval"
                    | "."
                    | "source"
                    | "exec"
                    | "command"
                    | "builtin"
            )
    }) {
        return Err(unsupported());
    }
    Ok(parts)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalState {
    Pending,
    Approved,
    Denied,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Remember {
    #[default]
    Once,
    Session,
    Project,
}

pub(crate) enum ApprovalDecision {
    Once,
    Recheck,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub agent: String,
    pub tool: String,
    pub arguments_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Value>,
    pub state: ApprovalState,
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<PermissionResource>,
    pub remember_options: Vec<Remember>,
}

pub(crate) fn display_resources(
    request: &ApprovalRequest,
    arguments: &Value,
) -> Vec<PermissionResource> {
    let mut resources = request.resources.clone();
    for resource in &mut resources {
        if let Some(command) = &mut resource.command {
            #[cfg(target_os = "linux")]
            {
                *command = if matches!(request.tool.as_str(), "managed_shell" | "resource_run")
                    && arguments.get("secret_env").is_some()
                {
                    "[REDACTED command]".into()
                } else {
                    crate::terminal::redact(command, &[])
                };
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = arguments;
                *command = crate::traces::TraceStore::redact(command);
            }
        }
    }
    resources
}

pub(crate) struct ApprovalScope<'a> {
    pub project: Option<&'a str>,
    pub session: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub card: Option<&'a str>,
    pub caller: &'a str,
}

impl ApprovalScope<'_> {
    fn key(&self, resources: &[PermissionResource]) -> String {
        let scope = serde_json::json!([self.project, self.session, self.caller, resources]);
        crate::types::revision_of(scope.to_string().as_bytes())
    }
}

enum RequestMode<'a> {
    Standard { once_only: bool },
    Preview(&'a Value),
}

enum DecisionSource<'a> {
    Trusted,
    External,
    SignedIn {
        role: Role,
        reviewed_hash: Option<&'a str>,
    },
}

#[derive(Debug)]
pub struct PermissionStore {
    conn: Mutex<Connection>,
    event_log: Option<std::sync::Arc<crate::event_memory::EventLog>>,
}

impl PermissionStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_shared(path, true)
    }

    /// `recover` ends the approvals that waited in an earlier controller. Set
    /// it only when no other controller uses the state.
    pub(crate) fn open_shared(path: &Path, recover: bool) -> Result<Self, String> {
        let mut conn = Connection::open(path).map_err(db_error)?;
        conn.busy_timeout(Duration::from_secs(30))
            .map_err(db_error)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_error)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS tool_permission_sets (
                agent TEXT PRIMARY KEY NOT NULL,
                policy_json TEXT NOT NULL,
                generation TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS tool_approval_requests_v2 (
                id TEXT PRIMARY KEY NOT NULL,
                agent TEXT NOT NULL,
                tool TEXT NOT NULL,
                arguments_hash TEXT NOT NULL,
                state TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'denied')),
                created_at TEXT NOT NULL,
                project TEXT,
                session TEXT,
                scope_key TEXT NOT NULL DEFAULT '',
                resources TEXT NOT NULL DEFAULT '[]',
                remembered INTEGER NOT NULL DEFAULT 0,
                consumed INTEGER NOT NULL DEFAULT 0
            );
            CREATE UNIQUE INDEX IF NOT EXISTS tool_approvals_unconsumed
            ON tool_approval_requests_v2 (agent, tool, arguments_hash, scope_key) WHERE consumed = 0;
            CREATE INDEX IF NOT EXISTS tool_approvals_v2_pending
            ON tool_approval_requests_v2 (created_at, id) WHERE state = 'pending';
            CREATE TABLE IF NOT EXISTS tool_session_grants (
                project TEXT NOT NULL,
                session TEXT NOT NULL,
                agent TEXT NOT NULL,
                tool TEXT NOT NULL,
                resource TEXT NOT NULL,
                PRIMARY KEY (project, session, agent, tool, resource)
            );",
        )
        .map_err(db_error)?;
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tool_permission_sets') WHERE name = 'generation')",
            [], |row| row.get::<_, bool>(0),
        ).map_err(db_error)? {
            tx.execute("ALTER TABLE tool_permission_sets ADD COLUMN generation TEXT NOT NULL DEFAULT ''", [])
                .map_err(db_error)?;
        }
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tool_approval_requests_v2') WHERE name = 'once_only')",
            [], |row| row.get::<_, bool>(0),
        ).map_err(db_error)? {
            tx.execute("ALTER TABLE tool_approval_requests_v2 ADD COLUMN once_only INTEGER NOT NULL DEFAULT 0", [])
                .map_err(db_error)?;
        }
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tool_approval_requests_v2') WHERE name = 'proposal')",
            [], |row| row.get::<_, bool>(0),
        ).map_err(db_error)? {
            tx.execute("ALTER TABLE tool_approval_requests_v2 ADD COLUMN proposal TEXT", [])
                .map_err(db_error)?;
        }
        let legacy: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'tool_approval_requests')",
            [], |row| row.get(0),
        ).map_err(db_error)?;
        if legacy {
            tx.execute_batch(
                "INSERT INTO tool_approval_requests_v2 (id, agent, tool, arguments_hash, state, created_at)
                 SELECT id, agent, tool, arguments_hash, state, created_at FROM tool_approval_requests;
                 DROP TABLE tool_approval_requests;",
            ).map_err(db_error)?;
        }
        if recover {
            // A model call waiting for this exact preview cannot survive restart.
            let exact_tools: Vec<&str> = crate::agent_change_tool::TOOLS
                .iter()
                .chain(crate::extension_change_tool::TOOLS.iter())
                .copied()
                .chain(std::iter::once(crate::sandbox_install::NAME))
                .collect();
            let placeholders = exact_tools
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            tx.execute(
                &format!(
                    "UPDATE tool_approval_requests_v2 SET state = 'denied', consumed = 1
                     WHERE tool IN ({placeholders}) AND consumed = 0 AND state IN ('pending', 'approved')"
                ),
                rusqlite::params_from_iter(exact_tools.iter().copied()),
            )
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        Ok(Self {
            conn: Mutex::new(conn),
            event_log: None,
        })
    }

    pub(crate) fn with_event_log(
        mut self,
        log: std::sync::Arc<crate::event_memory::EventLog>,
    ) -> Self {
        if log.enabled() {
            self.event_log = Some(log);
        }
        self
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::open(Path::new(":memory:"))
    }

    pub fn set(&self, agent: &str, set: &PermissionSet) -> Result<(), String> {
        set.validate()?;
        let conn = self.lock()?;
        write_set(&conn, agent, set)
    }

    /// True when an operator saved a policy. Without one, `get` reports the
    /// built-in deny-all default, which a human must be able to tell apart.
    pub fn saved(&self, agent: &str) -> Result<bool, String> {
        let found: Option<i64> = self
            .lock()?
            .query_row(
                "SELECT 1 FROM tool_permission_sets WHERE agent = ?1",
                [agent],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        Ok(found.is_some())
    }

    pub fn get(&self, agent: &str) -> Result<PermissionSet, String> {
        let conn = self.lock()?;
        read_set(&conn, agent)
    }

    pub(crate) fn stored_policy(&self, agent: &str) -> Result<StoredPolicy, String> {
        let conn = self.lock()?;
        read_stored_policy(&conn, agent)
    }

    pub(crate) fn replace_named_policy(
        &self,
        agents: &crate::agents::AgentRegistry,
        definition: &crate::agents::StoredAgentDefinition,
        expected: &StoredPolicy,
        next: &PermissionSet,
    ) -> Result<(), String> {
        next.validate()?;
        let name = &definition.definition.name;
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        if read_stored_policy(&tx, name)? != *expected {
            return Err("The stored policy changed. Request a new approval.".into());
        }
        // Same lock order as with_unsaved_agent: permissions then catalog.
        agents.with_named_policy_target(definition, || {
            write_set(&tx, name, next)?;
            tx.commit().map_err(db_error)
        })
    }

    /// Creating an identity must not attach existing rules or grants to its
    /// new instructions. Keep permission writers out until creation finishes.
    pub(crate) fn with_unsaved_agent<T>(
        &self,
        agent: &str,
        create: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let found: bool = tx
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM tool_permission_sets WHERE agent = ?1
                     UNION ALL SELECT 1 FROM tool_session_grants WHERE agent = ?1
                     UNION ALL SELECT 1 FROM tool_approval_requests_v2
                         WHERE agent = ?1 AND consumed = 0 AND state IN ('pending', 'approved')
                 )",
                [agent],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        if found {
            return Err(format!("Agent '{agent}' already has permission records."));
        }
        create()
    }

    pub(crate) fn approval_role(&self, id: &str, approve: bool) -> Result<Option<Role>, String> {
        let row: Option<(String, Option<String>)> = self
            .lock()?
            .query_row(
                "SELECT tool, proposal FROM tool_approval_requests_v2 WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db_error)?;
        Ok(row.and_then(|(tool, preview)| {
            if approve && requires_approval_preview(&tool) {
                let preview = preview.and_then(|preview| serde_json::from_str(&preview).ok());
                // Resolution rejects malformed previews even for Admins.
                Some(
                    crate::agent_change_tool::approval_role(&tool, preview.as_ref())
                        .unwrap_or(Role::Admin),
                )
            } else {
                requires_signed_in_operator(&tool).then_some(Role::Operator)
            }
        }))
    }

    /// Legacy exact-call workflow for API clients (not a model grant).
    pub fn request(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
    ) -> Result<ApprovalRequest, String> {
        self.request_inner(agent, tool, arguments_hash, None, &[], false)
    }

    pub(crate) fn request_inner(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
        scope: Option<&ApprovalScope<'_>>,
        resources: &[PermissionResource],
        once_only: bool,
    ) -> Result<ApprovalRequest, String> {
        self.save_request(
            agent,
            tool,
            arguments_hash,
            scope,
            resources,
            RequestMode::Standard { once_only },
        )
    }

    pub(crate) fn request_with_proposal(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
        scope: &ApprovalScope<'_>,
        resources: &[PermissionResource],
        proposal: &Value,
    ) -> Result<ApprovalRequest, String> {
        self.save_request(
            agent,
            tool,
            arguments_hash,
            Some(scope),
            resources,
            RequestMode::Preview(proposal),
        )
    }

    fn save_request(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
        scope: Option<&ApprovalScope<'_>>,
        resources: &[PermissionResource],
        mode: RequestMode<'_>,
    ) -> Result<ApprovalRequest, String> {
        let (once_only, proposal) = match mode {
            RequestMode::Preview(proposal) if requires_approval_preview(tool) => {
                crate::agent_change_tool::approval_role(tool, Some(proposal))?;
                if crate::types::revision_of(proposal.to_string().as_bytes()) != arguments_hash {
                    return Err("The approval hash does not match its exact preview.".into());
                }
                (true, Some(proposal))
            }
            RequestMode::Preview(_) => return Err("Invalid approval proposal.".into()),
            RequestMode::Standard { .. } if requires_approval_preview(tool) => {
                return Err("This tool requires an exact approval preview.".into())
            }
            RequestMode::Standard { once_only } => (once_only, None),
        };
        let proposal_json = proposal.map(Value::to_string);
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let key = scope.map(|scope| scope.key(resources)).unwrap_or_default();
        let resource_json = serde_json::to_string(resources).map_err(|err| err.to_string())?;
        tx.execute(
            "INSERT OR IGNORE INTO tool_approval_requests_v2
             (id, agent, tool, arguments_hash, state, created_at, project, session, scope_key, resources, once_only, proposal)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                Uuid::new_v4().to_string(), agent, tool, arguments_hash,
                Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
                scope.and_then(|s| s.project), scope.and_then(|s| s.session), key, resource_json, once_only, proposal_json
            ],
        ).map_err(db_error)?;
        let request = tx.query_row(
            &format!(
                "SELECT {APPROVAL_COLUMNS} FROM tool_approval_requests_v2
                 WHERE agent = ?1 AND tool = ?2 AND arguments_hash = ?3 AND scope_key = ?4 AND consumed = 0"
            ),
            params![agent, tool, arguments_hash, key],
            read_approval,
        ).map_err(db_error)?;
        if request.proposal.as_ref() != proposal {
            return Err("The approval request has a different proposal.".into());
        }
        tx.commit().map_err(db_error)?;
        if let Some(log) = &self.event_log {
            log.record(
                crate::event_memory::Scope {
                    project: scope.and_then(|s| s.project).unwrap_or_default(),
                    profile: scope.and_then(|s| s.profile).unwrap_or_default(),
                    session: scope.and_then(|s| s.session),
                    card: scope.and_then(|s| s.card),
                },
                "approval.request",
                serde_json::json!({"id":request.id,"tool":request.tool}),
                Some(&format!("approval:{}", request.id)),
            );
        }
        Ok(request)
    }

    pub fn approve(&self, id: &str) -> Result<ApprovalRequest, String> {
        self.approve_with(id, Remember::Once)
    }

    pub fn approve_with(&self, id: &str, remember: Remember) -> Result<ApprovalRequest, String> {
        self.resolve(id, "approved", remember, DecisionSource::Trusted)
    }

    pub fn deny(&self, id: &str) -> Result<ApprovalRequest, String> {
        self.resolve(id, "denied", Remember::Once, DecisionSource::Trusted)
    }

    pub(crate) fn resolve_external(
        &self,
        id: &str,
        approve: bool,
        remember: Remember,
        signed_in_role: Option<Role>,
        reviewed_hash: Option<&str>,
    ) -> Result<ApprovalRequest, String> {
        let source =
            signed_in_role.map_or(DecisionSource::External, |role| DecisionSource::SignedIn {
                role,
                reviewed_hash,
            });
        let state = if approve { "approved" } else { "denied" };
        let mut request = self.resolve(id, state, remember, source)?;
        request.proposal = None;
        Ok(request)
    }

    fn resolve(
        &self,
        id: &str,
        state: &str,
        remember: Remember,
        source: DecisionSource<'_>,
    ) -> Result<ApprovalRequest, String> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let request = tx
            .query_one(
                &format!(
                    "UPDATE tool_approval_requests_v2 SET state = ?2
                 WHERE id = ?1 AND state = 'pending' AND consumed = 0
                 RETURNING {APPROVAL_COLUMNS}"
                ),
                params![id, state],
                read_approval,
            )
            .optional()
            .map_err(db_error)?
            .ok_or_else(|| format!("approval request {id} does not exist or is already final"))?;
        let preview_role = if state == "approved" && requires_approval_preview(&request.tool) {
            let proposal = request
                .proposal
                .as_ref()
                .ok_or("The approval does not have a valid exact preview.")?;
            if crate::types::revision_of(proposal.to_string().as_bytes()) != request.arguments_hash
            {
                return Err("The pending approval hash does not match its exact preview.".into());
            }
            Some(crate::agent_change_tool::approval_role(
                &request.tool,
                Some(proposal),
            )?)
        } else {
            None
        };
        match source {
            DecisionSource::Trusted if preview_role == Some(Role::Admin) => {
                return Err("Sign in as an Admin to approve this agent policy change.".into());
            }
            DecisionSource::External if requires_signed_in_operator(&request.tool) => {
                return Err("Sign in as an Operator to decide this agent change.".into());
            }
            DecisionSource::SignedIn {
                role,
                reviewed_hash,
            } => {
                if preview_role.is_some_and(|required| role < required)
                    || (requires_signed_in_operator(&request.tool) && role < Role::Operator)
                {
                    return Err("Your role cannot decide this agent change.".into());
                }
                if preview_role.is_some() && reviewed_hash != Some(request.arguments_hash.as_str())
                {
                    return Err("The reviewed hash must match the pending approval preview.".into());
                }
            }
            _ => {}
        }
        if preview_role.is_some() && remember != Remember::Once {
            return Err("This agent change requires one-time approval.".into());
        }
        if !request.remember_options.contains(&remember) {
            return Err("this request cannot be remembered at that scope".into());
        }
        if remember != Remember::Once {
            let mut set = read_set(&tx, &request.agent)?;
            for resource in &request.resources {
                let normalized = resource.command.as_deref().and_then(|command| {
                    split_commands(command).ok().and_then(|parts| {
                        parts.into_iter().next().map(|(_, normalized)| normalized)
                    })
                });
                let project = request.project.as_deref();
                let tool = &request.tool;
                // Some board moves Ask even under a default Allow. Save a
                // matching rule in that case; a default is not an explicit
                // grant and the live recheck would still Ask.
                let board_asks = crate::board_tools::WriteTool::find(tool)
                    .is_some_and(|tool| tool.move_requires_ask(resource.name.as_deref()));
                match set.evaluate_resource(project, tool, resource, normalized.as_deref()) {
                    ToolPermission::Deny => {
                        return Err("the current policy denies this resource".into())
                    }
                    // resource_run also inherits managed_shell. An explicit
                    // Ask there still needs a scoped receipt even if this
                    // tool's own rule is Allow.
                    ToolPermission::Allow
                        if request.tool != "resource_run"
                            && (!board_asks
                                || set.matching_permission(
                                    project,
                                    tool,
                                    resource,
                                    normalized.as_deref(),
                                ) == Some(ToolPermission::Allow)) =>
                    {
                        continue
                    }
                    ToolPermission::Allow | ToolPermission::Ask => {}
                }
                match remember {
                    Remember::Session => {
                        let resource =
                            serde_json::to_string(resource).map_err(|err| err.to_string())?;
                        tx.execute(
                            "INSERT OR IGNORE INTO tool_session_grants (project, session, agent, tool, resource)
                             VALUES (?1, ?2, ?3, ?4, ?5)",
                            params![request.project, request.session, request.agent, request.tool, resource],
                        ).map_err(db_error)?;
                    }
                    Remember::Project => {
                        set.use_ordered_rules();
                        set.rules.push(ToolRule::Ordered(OrderedRule {
                            tool: request.tool.clone(),
                            permission: ToolPermission::Allow,
                            project: request.project.clone(),
                            literal: true,
                            resource: resource.clone(),
                        }));
                    }
                    Remember::Once => unreachable!(),
                }
            }
            if remember == Remember::Project {
                write_set(&tx, &request.agent, &set)?;
            }
            // Nonzero remains a remembered decision for rechecks. The
            // transcript distinguishes an Always rule from a session grant.
            tx.execute(
                "UPDATE tool_approval_requests_v2 SET remembered = ?2, consumed = 1 WHERE id = ?1",
                params![id, if remember == Remember::Project { 2 } else { 1 }],
            )
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        self.record_decision(
            &request.id,
            &request.tool,
            request.project.as_deref(),
            state,
        );
        Ok(request)
    }

    fn record_decision(&self, id: &str, tool: &str, project: Option<&str>, state: &str) {
        if let Some(log) = &self.event_log {
            log.record_decision(
                &format!("approval:{id}"),
                project,
                None,
                "approval.decision",
                serde_json::json!({"id":id,"tool":tool,"state":state}),
            );
        }
    }

    pub(crate) fn session_allows(
        &self,
        scope: &ApprovalScope<'_>,
        agent: &str,
        tool: &str,
        resources: &[PermissionResource],
    ) -> Result<bool, String> {
        let (Some(project), Some(session)) = (scope.project, scope.session) else {
            return Ok(false);
        };
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT EXISTS(SELECT 1 FROM tool_session_grants
             WHERE project = ?1 AND session = ?2 AND agent = ?3 AND tool = ?4 AND resource = ?5)",
            )
            .map_err(db_error)?;
        for resource in resources {
            if !resource.can_be_remembered(tool) {
                return Ok(false);
            }
            let resource = serde_json::to_string(resource).map_err(|err| err.to_string())?;
            if !stmt
                .query_row(params![project, session, agent, tool, resource], |row| {
                    row.get::<_, bool>(0)
                })
                .map_err(db_error)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Claim a once grant atomically so concurrent calls cannot both run.
    pub(crate) fn take_decision(
        &self,
        id: &str,
        deadline: Instant,
        cancelled: impl Fn() -> bool,
        on_heartbeat: Option<&dyn Fn()>,
    ) -> Result<Option<ApprovalDecision>, String> {
        let mut last_heartbeat = Instant::now();
        loop {
            if cancelled() {
                return Ok(None);
            }
            if let Some(heartbeat) = on_heartbeat {
                if last_heartbeat.elapsed() >= crate::interactions::WAIT_HEARTBEAT_INTERVAL {
                    heartbeat();
                    last_heartbeat = Instant::now();
                }
            }
            {
                let conn = self.lock()?;
                let approved = conn
                    .execute(
                        "UPDATE tool_approval_requests_v2 SET consumed = 1
                     WHERE id = ?1 AND state = 'approved' AND consumed = 0 AND scope_key != ''",
                        [id],
                    )
                    .map_err(db_error)?;
                if approved != 0 {
                    return Ok(Some(ApprovalDecision::Once));
                }
                let (remembered, denied): (bool, bool) = conn.query_row(
                    "SELECT remembered, state = 'denied' OR consumed != 0 FROM tool_approval_requests_v2 WHERE id = ?1",
                    [id], |row| Ok((row.get(0)?, row.get(1)?)),
                ).map_err(db_error)?;
                if remembered {
                    return Ok(Some(ApprovalDecision::Recheck));
                }
                if denied {
                    return Ok(Some(ApprovalDecision::Denied));
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            let wait_for = if on_heartbeat.is_some() {
                remaining.min(Duration::from_millis(250)).min(
                    crate::interactions::WAIT_HEARTBEAT_INTERVAL
                        .saturating_sub(last_heartbeat.elapsed()),
                )
            } else {
                remaining.min(Duration::from_millis(250))
            };
            std::thread::sleep(wait_for);
        }
    }

    pub fn pending(&self, agent: Option<&str>) -> Result<Vec<ApprovalRequest>, String> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare(&format!(
                "SELECT {APPROVAL_COLUMNS} FROM tool_approval_requests_v2
                 WHERE state = 'pending' AND (?1 IS NULL OR agent = ?1)
                 ORDER BY created_at, id"
            ))
            .map_err(db_error)?;
        let rows = statement
            .query_map([agent], read_approval)
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    /// A transcript can show the decision, not the approval grant or the
    /// operator-only exact proposal. Bind it to its originating session.
    pub(crate) fn transcript_decision(
        &self,
        session: Option<&str>,
        id: &str,
    ) -> Result<Option<(String, bool)>, String> {
        self.lock()?
            .query_row(
                "SELECT CASE WHEN state = 'denied' AND consumed = 1 THEN 'expired' ELSE state END,
                    remembered = 2 FROM tool_approval_requests_v2
             WHERE id = ?1 AND session IS ?2",
                params![id, session],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db_error)
    }

    /// Close only an unanswered request. An operator decision that arrived
    /// before this write must win over expiration.
    pub(crate) fn expire_pending(&self, id: &str) -> Result<bool, String> {
        let updated: Option<(String, Option<String>)> = self
            .lock()?
            .query_one(
                "UPDATE tool_approval_requests_v2 SET state = 'denied', consumed = 1
                 WHERE id = ?1 AND state = 'pending' RETURNING tool, project",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db_error)?;
        let Some((tool, project)) = updated else {
            return Ok(false);
        };
        self.record_decision(id, &tool, project.as_deref(), "expired");
        Ok(true)
    }

    /// Signed-in operators can re-read what was reviewed. Never attach this
    /// to the durable transcript or send it in a live stream.
    pub(crate) fn transcript_review(
        &self,
        session: Option<&str>,
        id: &str,
    ) -> Result<Option<ApprovalRequest>, String> {
        self.lock()?
            .query_row(
                &format!(
                    "SELECT {APPROVAL_COLUMNS} FROM tool_approval_requests_v2
             WHERE id = ?1 AND session IS ?2 AND state != 'pending' AND proposal IS NOT NULL"
                ),
                params![id, session],
                read_approval,
            )
            .optional()
            .map_err(db_error)
    }

    pub fn wait_for_decision(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
        deadline: Instant,
    ) -> Result<Option<bool>, String> {
        loop {
            let decision = self.decision(agent, tool, arguments_hash)?;
            if decision.is_some() || Instant::now() >= deadline {
                return Ok(decision);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Return a legacy exact-call decision, never a grant from another scope.
    pub fn decision(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
    ) -> Result<Option<bool>, String> {
        self.lock()?
            .query_row(
                "SELECT state = 'approved' FROM tool_approval_requests_v2
                 WHERE agent = ?1 AND tool = ?2 AND arguments_hash = ?3
                   AND scope_key = '' AND state != 'pending'",
                params![agent, tool, arguments_hash],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.conn
            .lock()
            .map_err(|_| "permission store lock poisoned".into())
    }
}

fn write_set(conn: &Connection, agent: &str, set: &PermissionSet) -> Result<(), String> {
    let policy_json = serde_json::to_string(set).map_err(|error| error.to_string())?;
    conn.execute(
        "INSERT INTO tool_permission_sets (agent, policy_json, generation) VALUES (?1, ?2, ?3)
                 ON CONFLICT(agent) DO UPDATE
                 SET policy_json = excluded.policy_json, generation = excluded.generation",
        params![agent, policy_json, Uuid::new_v4().to_string()],
    )
    .map_err(db_error)?;
    Ok(())
}

fn read_set(conn: &Connection, agent: &str) -> Result<PermissionSet, String> {
    Ok(read_stored_policy(conn, agent)?.policy)
}

fn read_stored_policy(conn: &Connection, agent: &str) -> Result<StoredPolicy, String> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT policy_json, generation FROM tool_permission_sets WHERE agent = ?1",
            [agent],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    match row {
        Some((json, generation)) => {
            let policy: PermissionSet =
                serde_json::from_str(&json).map_err(|error| error.to_string())?;
            policy.validate()?;
            Ok(StoredPolicy {
                generation: Some(generation),
                policy,
            })
        }
        None => Ok(StoredPolicy {
            generation: None,
            policy: PermissionSet::new(ToolPermission::Deny),
        }),
    }
}

fn read_approval(row: &Row<'_>) -> rusqlite::Result<ApprovalRequest> {
    let state = match row.get_ref(4)?.as_str()? {
        "pending" => ApprovalState::Pending,
        "approved" => ApprovalState::Approved,
        "denied" => ApprovalState::Denied,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                4,
                Type::Text,
                "invalid approval state".into(),
            ))
        }
    };
    let created_at = row.get_ref(5)?.as_str()?.parse().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(5, Type::Text, Box::new(error))
    })?;
    let project: Option<String> = row.get(6)?;
    let session: Option<String> = row.get(7)?;
    let resources: Vec<PermissionResource> = serde_json::from_str(row.get_ref(9)?.as_str()?)
        .map_err(|err| rusqlite::Error::FromSqlConversionFailure(9, Type::Text, Box::new(err)))?;
    let proposal = row
        .get::<_, Option<String>>(11)?
        .map(|json| serde_json::from_str(&json))
        .transpose()
        .map_err(|err| rusqlite::Error::FromSqlConversionFailure(11, Type::Text, Box::new(err)))?;
    let tool: String = row.get(2)?;
    let mut remember_options = vec![Remember::Once];
    if !row.get::<_, bool>(10)?
        && !resources.is_empty()
        && resources
            .iter()
            .all(|resource| resource.can_be_remembered(&tool))
        && project.is_some()
    {
        if session.is_some() {
            remember_options.push(Remember::Session);
        }
        remember_options.push(Remember::Project);
    }
    Ok(ApprovalRequest {
        id: row.get(0)?,
        agent: row.get(1)?,
        tool,
        arguments_hash: row.get(3)?,
        proposal,
        state,
        created_at,
        project,
        session,
        resources,
        remember_options,
    })
}

fn db_error(error: rusqlite::Error) -> String {
    error.to_string()
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use crate::run_context::{RunContext, RunIdentity};
    use crate::tool_call_policy::{decide, Call, Decision, Dispatch};
    use crate::{
        platform::PlatformCapabilities,
        tools::{ToolContext, ToolServices},
        workspace::Workspace,
    };

    #[test]
    fn resource_guard_review_approval_binds_resource_and_exclusive() {
        let root = crate::types::scratch_root();
        let ctx = ToolContext {
            workspace: std::sync::Arc::new(Workspace::new(root.clone())),
            root,
            card_id: "fixture".into(),
            owner: "fixture".into(),
            services: Default::default(),
            board: None,
            journal: None,
        };
        let ask = PermissionSet::new(ToolPermission::Ask);
        let resources = |name, exclusive| {
            ToolCheck::evaluate(
                &ask,
                "resource_run",
                &serde_json::json!({"command":"true","resource":name,"exclusive":exclusive}),
                &ctx,
            )
            .unwrap()
            .resources
        };
        let first = resources("build", false);
        for other in [resources("gpu", false), resources("build", true)] {
            assert!(
                !first[0].matches(&other[0], true, None),
                "remembered scope must not match {other:?}"
            );
        }
    }

    fn policy_context() -> ToolContext<'static> {
        let root = crate::types::scratch_root();
        std::fs::create_dir_all(&root).unwrap();
        ToolContext {
            workspace: std::sync::Arc::new(Workspace::new(root.clone())),
            root,
            card_id: "fixture".into(),
            owner: "fixture".into(),
            services: ToolServices {
                project: Some("p".into()),
                ..Default::default()
            },
            board: None,
            journal: None,
        }
    }

    const OPAQUE: &str = "cargo build 2>&1 | tail -5";

    #[test]
    fn a_command_that_cannot_be_analysed_is_approved_once_only() {
        let store = PermissionStore::open_in_memory().unwrap();
        let ask = PermissionSet::new(ToolPermission::Ask);
        store.set("worker", &ask).unwrap();
        let ctx = policy_context();
        let scope = ApprovalScope {
            project: Some("p"),
            session: Some("s"),
            profile: None,
            card: None,
            caller: "chat",
        };
        for tool in ["resource_run", "managed_shell"] {
            let args = serde_json::json!({"command":OPAQUE,"resource":"build"});
            let check = ToolCheck::evaluate(&ask, tool, &args, &ctx).unwrap();
            let request = store
                .request_inner("worker", tool, tool, Some(&scope), &check.ask, false)
                .unwrap();
            assert_eq!(request.remember_options, [Remember::Once], "{tool}");
            for remember in [Remember::Session, Remember::Project] {
                assert!(store.approve_with(&request.id, remember).is_err(), "{tool}");
            }
        }
        assert_eq!(store.get("worker").unwrap(), ask);
    }

    #[test]
    fn a_remembered_grant_without_a_command_no_longer_matches() {
        let store = PermissionStore::open_in_memory().unwrap();
        let ctx = policy_context();
        let grant = PermissionResource {
            name: Some("build:shared".into()),
            ..Default::default()
        };
        store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO tool_session_grants VALUES ('p','s','worker','resource_run',?1)",
                [serde_json::to_string(&grant).unwrap()],
            )
            .unwrap();
        let scope = ApprovalScope {
            project: Some("p"),
            session: Some("s"),
            profile: None,
            card: None,
            caller: "chat",
        };
        assert!(!store
            .session_allows(
                &scope,
                "worker",
                "resource_run",
                std::slice::from_ref(&grant)
            )
            .unwrap());
        let mut set = PermissionSet::new(ToolPermission::Ask);
        set.rules.push(ToolRule::Ordered(OrderedRule {
            tool: "resource_run".into(),
            permission: ToolPermission::Allow,
            project: Some("p".into()),
            literal: true,
            resource: grant.clone(),
        }));
        for command in [OPAQUE, "rm -rf target"] {
            let args = serde_json::json!({"command":command,"resource":"build"});
            let check = ToolCheck::evaluate(&set, "resource_run", &args, &ctx).unwrap();
            assert!(!check.ask.is_empty(), "{command}");
        }
        assert!(!set.literal_command_grant(Some("p"), "resource_run", &grant));
    }

    #[test]
    fn phone_capabilities_override_agent_and_plan_permissions() {
        let store = PermissionStore::open_in_memory().unwrap();
        store
            .set("worker", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        let root = crate::types::scratch_root().canonicalize().unwrap();
        let ctx = ToolContext {
            workspace: std::sync::Arc::new(Workspace::new(root.clone())),
            root,
            card_id: "phone".into(),
            owner: "worker".into(),
            services: ToolServices {
                platform: PlatformCapabilities::android_for_test(),
                ..Default::default()
            },
            board: None,
            journal: None,
        };
        let policy = |planning| {
            RunContext::chat(
                RunIdentity::of(&ctx, "worker", None),
                Some(&store),
                planning,
                &[],
                &[],
            )
        };
        let check = |policy: &RunContext<'_>, tool, args: &Value| match decide(
            policy,
            &ctx,
            Call {
                id: "phone",
                tool,
                args,
            },
            &Dispatch::Inline,
            None,
        ) {
            Decision::Allow(_) => Ok(()),
            Decision::Deny(error) => Err(error.reason()),
            Decision::Ask(_) => panic!("unexpected approval request"),
        };
        let planning = policy(true);
        for tool in [
            "managed_shell",
            "shell",
            "tests",
            "diagnostics",
            "lsp",
            "browser",
            "environment",
            "ssh",
            "runbook",
            "plugin_process",
            "formatter",
            "terminal",
            "workstation",
        ] {
            let result = check(&planning, tool, &serde_json::json!({"command":"true"}));
            assert_eq!(
                result.err().as_deref(),
                Some("Not available on this phone. Connect to a controller for this tool."),
                "{tool}"
            );
        }
        for tool in [
            "read",
            "glob",
            "grep",
            "board_inspect",
            "web_fetch",
            "web_search",
        ] {
            assert!(
                check(&planning, tool, &serde_json::json!({})).is_ok(),
                "{tool}"
            );
        }
        assert!(check(
            &policy(false),
            "attributed_edit",
            &serde_json::json!({"path":"note.txt"})
        )
        .is_ok());
    }

    /// The crash window between an operator approval and the commit: the request
    /// store is the only durable record, so a restart must revoke an
    /// approved-but-unconsumed exact extension approval instead of letting the
    /// next run redeem it. The agent family shares this cleanup; this is the
    /// extension-family proof that the cleanup covers it.
    #[test]
    fn reopening_the_store_revokes_an_unconsumed_extension_approval() {
        let path =
            crate::types::scratch_root().join(format!("ext-restart-{}.db", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(crate::types::scratch_root()).unwrap();
        // The exact preview the validator accepts for skill_create.
        let proposal = serde_json::json!({
            "kind": "skill_add", "name": "summaries", "scope": "project", "project_id": "p",
            "before_revision": "0".repeat(64), "source": {"kind": "created"},
            "content_digest": "a".repeat(64), "before": null,
            "after": {"kind": "skill", "name": "summaries", "config": {"instructions": "Review the diff.", "files": {}}}
        });
        let hash = crate::types::revision_of(proposal.to_string().as_bytes());
        let scope = ApprovalScope {
            project: Some("p"),
            session: Some("s"),
            profile: None,
            card: None,
            caller: "chat",
        };
        let id;
        {
            let store = PermissionStore::open(&path).unwrap();
            let request = store
                .request_with_proposal(
                    "orchestrator",
                    "skill_create",
                    &hash,
                    &scope,
                    &[],
                    &proposal,
                )
                .unwrap();
            id = request.id.clone();
            // The operator approves; the row is approved but unconsumed when the
            // controller crashes before the run claims the decision.
            store
                .resolve_external(&id, true, Remember::Once, Some(Role::Operator), Some(&hash))
                .unwrap();
        }
        let store = PermissionStore::open(&path).unwrap();
        assert!(
            store.pending(None).unwrap().is_empty(),
            "a restart revokes the approved-but-unconsumed approval"
        );
        assert!(
            matches!(
                store
                    .take_decision(&id, Instant::now(), || false, None)
                    .unwrap(),
                Some(ApprovalDecision::Denied)
            ),
            "the revoked approval can never be redeemed"
        );
        // A fresh proposal still works: the restart did not brick the store.
        let fresh = store
            .request_with_proposal(
                "orchestrator",
                "skill_create",
                &hash,
                &scope,
                &[],
                &proposal,
            )
            .unwrap();
        assert_eq!(fresh.state, ApprovalState::Pending);
        std::fs::remove_file(&path).ok();
    }

    /// An install approval binds to its exact preview: a malformed preview is
    /// never stored, a stored one is decided once by a signed-in Operator with
    /// the reviewed hash, and it can neither be redeemed late nor replayed. A
    /// restart revokes an approved-but-unconsumed one.
    #[test]
    fn request_install_approval_is_exact_one_time_and_never_redeemed_late() {
        let path = crate::types::scratch_root()
            .join(format!("install-approval-{}.db", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(crate::types::scratch_root()).unwrap();
        let valid = serde_json::json!({
            "kind": crate::sandbox_install::NAME,
            "source": "npm", "name": "fixture-tool", "version": "1.0.0",
            "reason": "Check the fixture", "project": "p", "agent": "worker",
            "workstation": "worker",
            "resolved": {"source": "npm", "name": "fixture-tool", "version": "1.0.0"}
        });
        let hash = crate::types::revision_of(valid.to_string().as_bytes());
        let scope = ApprovalScope {
            project: Some("p"),
            session: Some("s"),
            profile: None,
            card: None,
            caller: "install-call",
        };
        let store = PermissionStore::open(&path).unwrap();
        // A missing, widened, unpinned or redacted preview cannot be approved
        // by anyone: the request is never stored.
        let mutated = |change: fn(&mut serde_json::Map<String, Value>)| {
            let mut preview = valid.clone();
            change(preview.as_object_mut().unwrap());
            preview
        };
        let mut malformed = vec![
            serde_json::json!({"kind": crate::sandbox_install::NAME}),
            mutated(|object| {
                object.insert("kind".into(), serde_json::json!("agent_edit"));
            }),
            mutated(|object| {
                object.insert("scope".into(), serde_json::json!("project"));
            }),
            mutated(|object| {
                object.insert("name".into(), serde_json::json!(42));
            }),
            mutated(|object| {
                object.insert("name".into(), serde_json::json!(""));
            }),
            mutated(|object| {
                object.insert("source".into(), serde_json::json!("url"));
            }),
            mutated(|object| {
                object.insert(
                    "resolved".into(),
                    serde_json::json!({"source": "npm", "name": "other-tool", "version": "1.0.0"}),
                );
            }),
            mutated(|object| {
                object.insert(
                    "reason".into(),
                    serde_json::json!("password=hunter2 [redacted]"),
                );
            }),
            // A bundle preview resolves to staged bytes, never an empty object.
            serde_json::json!({
                "kind": crate::sandbox_install::NAME,
                "source": "catalog", "name": "bundle", "version": "1.0",
                "reason": "Check the fixture", "project": "p", "agent": "worker",
                "workstation": "worker", "resolved": []
            }),
            serde_json::json!({
                "kind": crate::sandbox_install::NAME,
                "source": "catalog", "name": "bundle", "version": "1.0",
                "reason": "Check the fixture", "project": "p", "agent": "worker",
                "workstation": "worker", "resolved": {}
            }),
        ];
        for preview in malformed {
            let hash = crate::types::revision_of(preview.to_string().as_bytes());
            assert!(store
                .request_with_proposal(
                    "worker",
                    crate::sandbox_install::NAME,
                    &hash,
                    &scope,
                    &[],
                    &preview
                )
                .is_err());
        }
        assert!(store.pending(Some("worker")).unwrap().is_empty());
        // A valid preview is stored once, bound to its hash, and only a
        // signed-in Operator with the reviewed hash decides it, once.
        let request = store
            .request_with_proposal(
                "worker",
                crate::sandbox_install::NAME,
                &hash,
                &scope,
                &[],
                &valid,
            )
            .unwrap();
        assert_eq!(request.state, ApprovalState::Pending);
        assert_eq!(request.remember_options, [Remember::Once]);
        assert_eq!(request.proposal.as_ref(), Some(&valid));
        assert!(matches!(
            store.approval_role(&request.id, true).unwrap(),
            Some(Role::Operator)
        ));
        assert!(store
            .resolve_external(
                &request.id,
                true,
                Remember::Once,
                Some(Role::Viewer),
                Some(&hash)
            )
            .is_err());
        assert!(store
            .resolve_external(
                &request.id,
                true,
                Remember::Once,
                Some(Role::Operator),
                None
            )
            .is_err());
        assert!(store
            .resolve_external(
                &request.id,
                true,
                Remember::Session,
                Some(Role::Operator),
                Some(&hash)
            )
            .is_err());
        store
            .resolve_external(
                &request.id,
                true,
                Remember::Once,
                Some(Role::Operator),
                Some(&hash),
            )
            .unwrap();
        // The approval is consumed by exactly one run; a replay is denied and
        // never installs twice.
        assert!(matches!(
            store
                .take_decision(&request.id, Instant::now(), || false, None)
                .unwrap(),
            Some(ApprovalDecision::Once)
        ));
        assert!(matches!(
            store
                .take_decision(&request.id, Instant::now(), || false, None)
                .unwrap(),
            Some(ApprovalDecision::Denied)
        ));
        // An unanswered window closes as expired; a late approval cannot redeem
        // it. A decision that lands first wins over expiration.
        let fresh = store
            .request_with_proposal(
                "worker",
                crate::sandbox_install::NAME,
                &hash,
                &scope,
                &[],
                &valid,
            )
            .unwrap();
        assert!(store.expire_pending(&fresh.id).unwrap());
        assert!(store
            .resolve_external(
                &fresh.id,
                true,
                Remember::Once,
                Some(Role::Operator),
                Some(&hash)
            )
            .is_err());
        assert!(matches!(
            store
                .take_decision(&fresh.id, Instant::now(), || false, None)
                .unwrap(),
            Some(ApprovalDecision::Denied)
        ));
        let decided = store
            .request_with_proposal(
                "worker",
                crate::sandbox_install::NAME,
                &hash,
                &scope,
                &[],
                &valid,
            )
            .unwrap();
        store
            .resolve_external(
                &decided.id,
                true,
                Remember::Once,
                Some(Role::Operator),
                Some(&hash),
            )
            .unwrap();
        assert!(!store.expire_pending(&decided.id).unwrap());
        assert!(matches!(
            store
                .take_decision(&decided.id, Instant::now(), || false, None)
                .unwrap(),
            Some(ApprovalDecision::Once)
        ));
        drop(store);
        // A crash after approval but before the run claims the decision:
        // reopening revokes it instead of letting the next run redeem it.
        let unconsumed;
        {
            let store = PermissionStore::open(&path).unwrap();
            let pending = store
                .request_with_proposal(
                    "worker",
                    crate::sandbox_install::NAME,
                    &hash,
                    &scope,
                    &[],
                    &valid,
                )
                .unwrap();
            unconsumed = pending.id.clone();
            store
                .resolve_external(
                    &unconsumed,
                    true,
                    Remember::Once,
                    Some(Role::Operator),
                    Some(&hash),
                )
                .unwrap();
        }
        let store = PermissionStore::open(&path).unwrap();
        assert!(store.pending(None).unwrap().is_empty());
        assert!(matches!(
            store
                .take_decision(&unconsumed, Instant::now(), || false, None)
                .unwrap(),
            Some(ApprovalDecision::Denied)
        ));
        // A fresh proposal still works: the cleanup did not brick the store.
        let again = store
            .request_with_proposal(
                "worker",
                crate::sandbox_install::NAME,
                &hash,
                &scope,
                &[],
                &valid,
            )
            .unwrap();
        assert_eq!(again.state, ApprovalState::Pending);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn tool_check_extracts_path_for_ast_and_host_for_docs_add_and_provider_web_search() {
        let root = std::path::PathBuf::from("/arboretum")
            .join(format!("entropy-tool-check-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("secrets")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("secrets/key.rs"), "fn secret() {}\n").unwrap();
        std::fs::write(root.join("src/ok.rs"), "fn ok() {}\n").unwrap();

        let providers = crate::provider_config::ProviderStore::open_in_memory().unwrap();
        let mut search_provider = providers
            .create_with_protocol(
                "gemini-blocked",
                crate::provider_config::ProviderKind::Hosted,
                "gemini-2.5-flash",
                Some("https://blocked.example/v1beta"),
                crate::provider_config::AuthSource::Env {
                    var: "ENTROPY_UNIT_SEARCH_KEY".into(),
                },
                crate::provider_config::ProviderProtocol::Gemini,
            )
            .unwrap();
        search_provider.models = vec!["capability:web_search".into()];
        providers.upsert(&search_provider).unwrap();
        std::env::set_var("ENTROPY_UNIT_SEARCH_KEY", "fixture-key");

        let ctx = ToolContext {
            workspace: std::sync::Arc::new(Workspace::new(root.clone())),
            root: root.clone(),
            card_id: "card".into(),
            owner: "worker".into(),
            services: ToolServices {
                project: Some("p".into()),
                providers: Some(&providers),
                ..Default::default()
            },
            board: None,
            journal: None,
        };
        let mut set = PermissionSet::new(ToolPermission::Allow);
        set.rules.push(ToolRule::Ordered(OrderedRule {
            tool: "*".into(),
            permission: ToolPermission::Deny,
            project: Some("p".into()),
            literal: false,
            resource: PermissionResource {
                path: Some("secrets/*".into()),
                ..Default::default()
            },
        }));
        set.rules.push(ToolRule::Ordered(OrderedRule {
            tool: "*".into(),
            permission: ToolPermission::Deny,
            project: Some("p".into()),
            literal: false,
            resource: PermissionResource {
                host: Some("blocked.example".into()),
                ..Default::default()
            },
        }));

        // ast with denied file, denied directory, whole checkout, and allowed file
        assert!(ToolCheck::evaluate(
            &set,
            "ast",
            &serde_json::json!({"action": "search", "pattern": "fn", "paths": ["secrets/key.rs"]}),
            &ctx,
        )
        .unwrap()
        .denied);
        assert!(
            ToolCheck::evaluate(
                &set,
                "ast",
                &serde_json::json!({"action": "search", "pattern": "fn", "paths": ["secrets"]}),
                &ctx,
            )
            .unwrap()
            .denied
        );
        assert!(
            ToolCheck::evaluate(
                &set,
                "ast",
                &serde_json::json!({"action": "search", "pattern": "fn"}),
                &ctx,
            )
            .unwrap()
            .denied
        );
        assert!(
            !ToolCheck::evaluate(
                &set,
                "ast",
                &serde_json::json!({"action": "search", "pattern": "fn", "paths": ["src/ok.rs"]}),
                &ctx,
            )
            .unwrap()
            .denied
        );

        // whole-checkout search tools respect path limits
        for tool in ["grep", "glob", "symbol_navigation"] {
            assert!(
                ToolCheck::evaluate(&set, tool, &serde_json::json!({"pattern": "fn"}), &ctx)
                    .unwrap()
                    .denied,
                "{tool} must be denied when path limits exist"
            );
        }

        // docs_add extracts host only for website sources
        assert!(ToolCheck::evaluate(
            &set,
            "docs_add",
            &serde_json::json!({"name": "site", "source": {"kind": "website", "url": "https://blocked.example/docs"}}),
            &ctx,
        )
        .unwrap()
        .denied);
        assert!(!ToolCheck::evaluate(
            &set,
            "docs_add",
            &serde_json::json!({"name": "local", "source": {"kind": "local", "path": "/tmp/docs"}}),
            &ctx,
        )
        .unwrap()
        .denied);

        // provider_web_search extracts endpoint host for chosen provider
        assert!(
            ToolCheck::evaluate(
                &set,
                "provider_web_search",
                &serde_json::json!({"query": "test", "provider_id": search_provider.id}),
                &ctx,
            )
            .unwrap()
            .denied
        );

        std::env::remove_var("ENTROPY_UNIT_SEARCH_KEY");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn ast_dir_wildcard_prefix_read_path_rules_and_default_gemini_host() {
        let root = std::path::PathBuf::from("/arboretum")
            .join(format!("entropy-tool-check-r1-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("secrets/sub")).unwrap();
        std::fs::create_dir_all(root.join("src/sub")).unwrap();
        std::fs::create_dir_all(root.join("src/secrets")).unwrap();
        std::fs::write(root.join("secrets/key.rs"), "fn secret() {}\n").unwrap();
        std::fs::write(root.join("src/ok.rs"), "fn ok() {}\n").unwrap();

        let providers = crate::provider_config::ProviderStore::open_in_memory().unwrap();
        let mut default_gemini = providers
            .create_with_protocol(
                "gemini-default",
                crate::provider_config::ProviderKind::Local,
                "gemini-2.5-flash",
                None,
                crate::provider_config::AuthSource::Env {
                    var: "ENTROPY_UNIT_DEFAULT_GEM_KEY".into(),
                },
                crate::provider_config::ProviderProtocol::Gemini,
            )
            .unwrap();
        default_gemini.models = vec!["capability:web_search".into()];
        providers.upsert(&default_gemini).unwrap();
        std::env::set_var("ENTROPY_UNIT_DEFAULT_GEM_KEY", "fixture-key");

        let ctx = ToolContext {
            workspace: std::sync::Arc::new(Workspace::new(root.clone())),
            root: root.clone(),
            card_id: "card".into(),
            owner: "worker".into(),
            services: ToolServices {
                project: Some("p".into()),
                providers: Some(&providers),
                ..Default::default()
            },
            board: None,
            journal: None,
        };

        let deny_rule = |tool: &str, path: &str| {
            let mut set = PermissionSet::new(ToolPermission::Allow);
            set.rules.push(ToolRule::Ordered(OrderedRule {
                tool: tool.into(),
                permission: ToolPermission::Deny,
                project: Some("p".into()),
                literal: false,
                resource: PermissionResource {
                    path: Some(path.into()),
                    ..Default::default()
                },
            }));
            set
        };

        // Wildcard patterns preceding dir must not bypass dir_has_path_limits.
        for (pattern, dir) in [
            ("secrets/**/key.rs", "secrets/sub"),
            ("sec*/key.rs", "secrets"),
            ("src/*/key.rs", "src/sub"),
            ("src/?ecrets/key.rs", "src/secrets"),
        ] {
            let set = deny_rule("*", pattern);
            assert!(
                ToolCheck::evaluate(
                    &set,
                    "ast",
                    &serde_json::json!({"action": "search", "pattern": "fn", "paths": [dir]}),
                    &ctx,
                )
                .unwrap()
                .denied,
                "pattern {pattern} must block ast on dir {dir}"
            );
        }
        // Disjoint directory remains allowed.
        assert!(
            !ToolCheck::evaluate(
                &deny_rule("*", "secrets/*"),
                "ast",
                &serde_json::json!({"action": "search", "pattern": "fn", "paths": ["src"]}),
                &ctx,
            )
            .unwrap()
            .denied
        );

        // ast file-path entries honor tool: "read" path rules, including over looser ast rules.
        let mut read_deny = deny_rule("read", "secrets/*");
        assert!(
            ToolCheck::evaluate(
                &read_deny,
                "ast",
                &serde_json::json!({"action": "search", "pattern": "fn", "paths": ["secrets/key.rs"]}),
                &ctx,
            )
            .unwrap()
            .denied
        );
        assert!(
            !ToolCheck::evaluate(
                &read_deny,
                "ast",
                &serde_json::json!({"action": "search", "pattern": "fn", "paths": ["src/ok.rs"]}),
                &ctx,
            )
            .unwrap()
            .denied
        );
        read_deny.rules.push(ToolRule::Ordered(OrderedRule {
            tool: "ast".into(),
            permission: ToolPermission::Allow,
            project: Some("p".into()),
            literal: false,
            resource: PermissionResource {
                path: Some("secrets/key.rs".into()),
                ..Default::default()
            },
        }));
        assert!(
            ToolCheck::evaluate(
                &read_deny,
                "ast",
                &serde_json::json!({"action": "search", "pattern": "fn", "paths": ["secrets/key.rs"]}),
                &ctx,
            )
            .unwrap()
            .denied
        );

        // default: deny with explicit ast allow is not blocked by absent read rules.
        let mut default_deny = PermissionSet::new(ToolPermission::Deny);
        default_deny.rules.push(ToolRule::Ordered(OrderedRule {
            tool: "ast".into(),
            permission: ToolPermission::Allow,
            project: Some("p".into()),
            literal: false,
            resource: PermissionResource {
                path: Some("src/*".into()),
                ..Default::default()
            },
        }));
        assert!(
            !ToolCheck::evaluate(
                &default_deny,
                "ast",
                &serde_json::json!({"action": "search", "pattern": "fn", "paths": ["src/ok.rs"]}),
                &ctx,
            )
            .unwrap()
            .denied
        );

        // provider_web_search resolves Gemini's default endpoint when endpoint is None.
        let mut host_deny = PermissionSet::new(ToolPermission::Allow);
        host_deny.rules.push(ToolRule::Ordered(OrderedRule {
            tool: "provider_web_search".into(),
            permission: ToolPermission::Deny,
            project: Some("p".into()),
            literal: false,
            resource: PermissionResource {
                host: Some("generativelanguage.googleapis.com".into()),
                ..Default::default()
            },
        }));
        assert!(
            ToolCheck::evaluate(
                &host_deny,
                "provider_web_search",
                &serde_json::json!({"query": "test", "provider_id": default_gemini.id}),
                &ctx,
            )
            .unwrap()
            .denied
        );

        std::env::remove_var("ENTROPY_UNIT_DEFAULT_GEM_KEY");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn diagnostics_command_evaluated_by_tool_check() {
        let root = crate::controller::Controller::scratch("diag-perm");
        std::fs::create_dir_all(&root).unwrap();
        let ctx = crate::tools::ToolContext {
            root: root.clone(),
            workspace: std::sync::Arc::new(crate::workspace::Workspace::new(root.clone())),
            card_id: "card-1".into(),
            owner: "worker".into(),
            services: crate::tools::ToolServices {
                project: Some("p".into()),
                ..Default::default()
            },
            board: None,
            journal: None,
        };

        let mut deny_rm = PermissionSet::new(ToolPermission::Allow);
        deny_rm.rules.push(ToolRule::Ordered(OrderedRule {
            tool: "diagnostics".into(),
            permission: ToolPermission::Deny,
            project: Some("p".into()),
            literal: false,
            resource: PermissionResource {
                command: Some("rm*".into()),
                ..Default::default()
            },
        }));
        assert!(
            ToolCheck::evaluate(
                &deny_rm,
                "diagnostics",
                &serde_json::json!({"command": "rm -rf ."}),
                &ctx,
            )
            .unwrap()
            .denied
        );
        assert!(
            !ToolCheck::evaluate(
                &deny_rm,
                "diagnostics",
                &serde_json::json!({"command": "echo ok"}),
                &ctx,
            )
            .unwrap()
            .denied
        );
        assert!(
            !ToolCheck::evaluate(&deny_rm, "diagnostics", &serde_json::json!({}), &ctx)
                .unwrap()
                .denied
        );

        let mut ask_npm = PermissionSet::new(ToolPermission::Allow);
        ask_npm.rules.push(ToolRule::Ordered(OrderedRule {
            tool: "diagnostics".into(),
            permission: ToolPermission::Ask,
            project: Some("p".into()),
            literal: false,
            resource: PermissionResource {
                command: Some("npm*".into()),
                ..Default::default()
            },
        }));
        assert!(!ToolCheck::evaluate(
            &ask_npm,
            "diagnostics",
            &serde_json::json!({"command": "npm test"}),
            &ctx,
        )
        .unwrap()
        .ask
        .is_empty());

        std::fs::write(root.join("Cargo.toml"), "[package]\nname='p'\n").unwrap();
        let mut deny_cargo = PermissionSet::new(ToolPermission::Allow);
        deny_cargo.rules.push(ToolRule::Ordered(OrderedRule {
            tool: "diagnostics".into(),
            permission: ToolPermission::Deny,
            project: Some("p".into()),
            literal: false,
            resource: PermissionResource {
                command: Some("cargo check*".into()),
                ..Default::default()
            },
        }));
        assert!(
            ToolCheck::evaluate(&deny_cargo, "diagnostics", &serde_json::json!({}), &ctx)
                .unwrap()
                .denied
        );
        assert!(
            !ToolCheck::evaluate(
                &deny_cargo,
                "diagnostics",
                &serde_json::json!({"command": "echo ok"}),
                &ctx,
            )
            .unwrap()
            .denied
        );
        std::fs::remove_dir_all(root).ok();
    }
}
