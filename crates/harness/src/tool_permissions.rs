//! Per-agent tool policy and durable approval requests.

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
    "id, agent, tool, arguments_hash, state, created_at, project, session, scope_key, resources, once_only";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOrder {
    Legacy,
    LastMatch,
}

impl PermissionSet {
    /// A map reads the whole checkout. Do not bypass a path-scoped policy
    /// for reading files by asking for signatures instead of contents.
    pub(crate) fn repo_map_has_path_limits(&self, project: Option<&str>) -> bool {
        self.rules.iter().any(|rule| {
            matches!(rule, ToolRule::Ordered(rule) if rule.resource.path.is_some()
                && (rule.matches_tool(project, "read") || rule.matches_tool(project, "repo_map")))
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
        let ordered = |rule: &ToolRule| {
            matches!(rule, ToolRule::Ordered(r)
            if r.matches_tool(project, tool) && r.resource.matches(resource, r.literal, normalized_command))
        };
        if self.order() == RuleOrder::LastMatch {
            return self
                .rules
                .iter()
                .rev()
                .find_map(|rule| match rule {
                    ToolRule::Legacy(r) if r.matches(tool) => Some(r.permission),
                    ToolRule::Ordered(r) if ordered(rule) => Some(r.permission),
                    _ => None,
                })
                .unwrap_or(self.default);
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
                return rule.permission;
            }
        }
        best_prefix.map_or(self.default, |(_, permission)| permission)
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

    pub(crate) fn has_command_matcher(&self, project: Option<&str>, tool: &str) -> bool {
        self.rules.iter().any(|rule| {
            matches!(rule, ToolRule::Ordered(r)
            if r.resource.command.is_some() && r.matches_tool(project, tool))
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
        if name == "repo_map" && set.repo_map_has_path_limits(project) {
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
        let mut resource = PermissionResource::default();
        let diagnostics_path = args["path"].as_str().filter(|s| !s.trim().is_empty());
        let commands = match name {
            "managed_shell" => arg("command"),
            "tests" => arg("command").or_else(|| Some("cargo test --quiet".into())),
            "diagnostics" if diagnostics_path.is_none() => Some("cargo check --quiet".into()),
            _ => None,
        };
        let mut normalized = Vec::new();
        let resources = if let Some(command) = commands {
            match split_commands(&command) {
                Ok(parts) => parts
                    .into_iter()
                    .map(|(command, canonical)| {
                        normalized.push(canonical);
                        PermissionResource {
                            command: Some(command),
                            ..Default::default()
                        }
                    })
                    .collect(),
                Err(err) if set.has_command_matcher(project, name) => return Err(err),
                // Keep complex commands under legacy policy, but do not
                // let them produce reusable grants for unanalyzed actions.
                Err(_) => vec![resource],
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
        } else {
            match name {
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
                        resource.path = Some(normalized_path(&ctx.root, &path)?);
                    }
                }
                "browser" if args["action"] == "open" => {
                    resource.host = arg("url").as_deref().and_then(host)
                }
                "web_fetch" => resource.host = arg("url").as_deref().and_then(host),
                "forge_status" | "forge_wait" => {
                    resource.host = Some(crate::forge_wait::permission_host(ctx, args)?);
                }
                "web_lookup" => {
                    if let Some(store) = ctx.services.providers {
                        resource.host = crate::provider_capabilities::pick_provider(
                            store,
                            crate::provider_capabilities::Capability::Search,
                            None,
                        )
                        .ok()
                        .and_then(|provider| provider.endpoint.as_deref().and_then(host));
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
            match set.evaluate_resource(
                project,
                name,
                resource,
                normalized.get(i).map(String::as_str),
            ) {
                ToolPermission::Deny => check.denied = true,
                ToolPermission::Ask => check.ask.push(resource.clone()),
                ToolPermission::Allow => {}
            }
        }
        Ok(check)
    }
}

fn host(url: &str) -> Option<String> {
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

enum ApprovalDecision {
    Once,
    Recheck,
    Denied,
}

pub(crate) enum CallAuthorization {
    Allowed,
    Approved,
    Pending(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub agent: String,
    pub tool: String,
    pub arguments_hash: String,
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

pub(crate) struct ApprovalScope<'a> {
    pub project: Option<&'a str>,
    pub session: Option<&'a str>,
    pub caller: &'a str,
}

impl ApprovalScope<'_> {
    fn key(&self, resources: &[PermissionResource]) -> String {
        let scope = serde_json::json!([self.project, self.session, self.caller, resources]);
        crate::types::revision_of(scope.to_string().as_bytes())
    }
}

pub(crate) struct CallPolicy<'a> {
    pub store: &'a PermissionStore,
    pub scope: ApprovalScope<'a>,
    pub agent: &'a str,
    pub ctx: &'a crate::tools::ToolContext<'a>,
    pub plan_read_only: bool,
    pub ceilings: &'a [PermissionSet],
}

pub(crate) fn plugin_http_allowed(ctx: &crate::tools::ToolContext<'_>) -> bool {
    let mut settings = match (&ctx.board, ctx.services.project.as_deref()) {
        (Some(board), Some(project)) => match board.project_settings(project) {
            Ok(settings) => settings,
            Err(_) => return false,
        },
        _ => Default::default(),
    };
    if let Some(profile) = &ctx.services.profile {
        profile.restrict_sandbox(&mut settings);
    }
    !settings.network_forbidden()
}

impl CallPolicy<'_> {
    pub(crate) fn planning_tool(name: &str) -> bool {
        matches!(
            name,
            "read"
                | "editor_read"
                | "update_plan"
                | "glob"
                | "grep"
                | "symbol_navigation"
                | "repo_map"
                | "diagnostics"
                | "ast"
                | "board_inspect"
                | "skills_list"
                | "skill_view"
                | "web_fetch"
                | "web_search"
                | "provider_web_search"
                | "web_lookup"
        )
    }

    pub(crate) fn check_plan(read_only: bool, name: &str, args: &Value) -> Result<(), String> {
        let query = match name {
            // Without a path diagnostics runs cargo check. AST rewrite
            // (even preview) and single-card inspection are not list queries.
            "diagnostics" => args["path"]
                .as_str()
                .is_some_and(|path| !path.trim().is_empty()),
            "ast" => {
                args["action"] == "search" && args.get("rewrite").is_none() && args["apply"] != true
            }
            "board_inspect" => args["card_id"]
                .as_str()
                .is_none_or(|id| id.trim().is_empty()),
            _ => Self::planning_tool(name),
        };
        if read_only && !query {
            Err(format!("plan mode: read only ({name})"))
        } else {
            Ok(())
        }
    }

    pub(crate) fn check_fetch_redirect(
        &self,
        initial: &str,
        target: &str,
        ancestors: &[String],
    ) -> Result<(), String> {
        let check =
            self.check_inherited("web_fetch", &serde_json::json!({"url": target}), ancestors)?;
        if check.denied {
            return Err("web_fetch redirect is denied by host permission".into());
        }
        // The dispatcher's existing approval applies to the initial host
        // only. Do not reuse it for a redirect that needs its own approval.
        if !check.ask.is_empty() && host(initial) != host(target) {
            return Err(
                "web_fetch redirect requires approval; fetch the destination directly".into(),
            );
        }
        Ok(())
    }

    pub(crate) fn check_inherited(
        &self,
        tool: &str,
        args: &Value,
        ancestors: &[String],
    ) -> Result<ToolCheck, String> {
        self.ctx.services.platform.check_tool(tool)?;
        Self::check_plan(self.plan_read_only, tool, args)?;
        if self
            .ctx
            .services
            .profile
            .as_deref()
            .is_some_and(|profile| !profile.tool_available(tool))
        {
            return Err(format!("tool {tool} is denied by the active profile"));
        }
        let set = self.store.get(self.agent)?;
        let evaluate = |set: &PermissionSet| {
            ToolCheck::evaluate(set, tool, args, self.ctx)
                .map_err(|err| format!("invalid permission resource for {tool}: {err}"))
        };
        let mut effective = evaluate(&set)?;
        let inherited = self
            .ceilings
            .iter()
            .chain(
                self.ctx
                    .services
                    .profile
                    .as_deref()
                    .filter(|profile| profile.specialist())
                    .map(|profile| &profile.config.permissions),
            )
            .map(|set| Ok(std::borrow::Cow::Borrowed(set)))
            .chain(
                ancestors
                    .iter()
                    .map(|ancestor| self.store.get(ancestor).map(std::borrow::Cow::Owned)),
            );
        for parent in inherited {
            let parent = evaluate(parent?.as_ref())?;
            effective.denied |= parent.denied;
            for resource in parent.ask {
                if !effective.ask.contains(&resource) {
                    effective.ask.push(resource);
                }
            }
        }
        Ok(effective)
    }

    /// The dispatchers share the same resource, approval and recheck rules.
    pub(crate) fn authorize(
        &self,
        tool: &str,
        args: &Value,
        wait: Duration,
        on_pending: impl FnOnce(&ApprovalRequest),
    ) -> Result<CallAuthorization, String> {
        self.authorize_inherited(tool, args, wait, &[], || false, on_pending)
    }

    pub(crate) fn authorize_inherited(
        &self,
        tool: &str,
        args: &Value,
        wait: Duration,
        ancestors: &[String],
        cancelled: impl Fn() -> bool,
        on_pending: impl FnOnce(&ApprovalRequest),
    ) -> Result<CallAuthorization, String> {
        let check = self.check_inherited(tool, args, ancestors)?;
        let denied = || format!("tool {tool} is denied for agent {}", self.agent);
        if check.denied {
            return Err(denied());
        }
        if let Some(store) = &self.ctx.services.plugins {
            let event = crate::plugin_api::envelope(
                "permission_evaluate",
                serde_json::json!({
                    "project_id": self.scope.project, "session_id": self.scope.session,
                    "agent": self.agent, "tool": tool, "arguments": args,
                }),
            );
            // An evaluation hook may only narrow CallPolicy's outcome. No
            // network request is made while an approval is still undecided.
            if let Some(reason) = store
                .emit_with_http("permission_evaluate", &event, true, false)
                .blocked
            {
                return Err(format!("tool {tool} blocked by plugin: {reason}"));
            }
        }
        let remembered = |check: &ToolCheck| {
            if check.ask.is_empty() {
                Ok(true)
            } else if ancestors.is_empty()
                && self.ceilings.is_empty()
                && !self
                    .ctx
                    .services
                    .profile
                    .as_deref()
                    .is_some_and(crate::profiles::Profile::specialist)
            {
                self.store
                    .session_allows(&self.scope, self.agent, tool, &check.ask)
            } else {
                // A reusable grant to one identity cannot grant another
                // identity's Ask permission.
                Ok(false)
            }
        };
        if remembered(&check)? {
            return Ok(CallAuthorization::Allowed);
        }
        let hash = crate::types::revision_of(args.to_string().as_bytes());
        let request = self.store.request_inner(
            self.agent,
            tool,
            &hash,
            Some(&self.scope),
            &check.ask,
            !ancestors.is_empty() || !self.ceilings.is_empty(),
        )?;
        if request.state == ApprovalState::Pending {
            on_pending(&request);
        }
        let decision = self
            .store
            .take_decision(&request.id, Instant::now() + wait, &cancelled)?;
        if cancelled() {
            let _ = self.store.deny(&request.id);
            return Err("session stopped".into());
        }
        let Some(decision) = decision else {
            return Ok(CallAuthorization::Pending(request.id));
        };
        if matches!(decision, ApprovalDecision::Denied) {
            return Err(format!("tool {tool} was denied by the operator"));
        }
        let fresh = self.check_inherited(tool, args, ancestors)?;
        let approved = match decision {
            ApprovalDecision::Once => fresh
                .ask
                .iter()
                .all(|resource| check.ask.contains(resource)),
            ApprovalDecision::Recheck => remembered(&fresh)?,
            ApprovalDecision::Denied => unreachable!(),
        };
        if fresh.denied {
            return Err(denied());
        }
        if fresh.resources != check.resources || !approved {
            return Err(format!(
                "tool {tool} permission changed while awaiting approval"
            ));
        }
        Ok(CallAuthorization::Approved)
    }
}

#[derive(Debug)]
pub struct PermissionStore {
    conn: Mutex<Connection>,
}

impl PermissionStore {
    pub fn open(path: &Path) -> Result<Self, String> {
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
                policy_json TEXT NOT NULL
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
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tool_approval_requests_v2') WHERE name = 'once_only')",
            [], |row| row.get::<_, bool>(0),
        ).map_err(db_error)? {
            tx.execute("ALTER TABLE tool_approval_requests_v2 ADD COLUMN once_only INTEGER NOT NULL DEFAULT 0", [])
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
        tx.commit().map_err(db_error)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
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

    /// Legacy exact-call workflow for API clients (not a model grant).
    pub fn request(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
    ) -> Result<ApprovalRequest, String> {
        self.request_inner(agent, tool, arguments_hash, None, &[], false)
    }

    fn request_inner(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
        scope: Option<&ApprovalScope<'_>>,
        resources: &[PermissionResource],
        once_only: bool,
    ) -> Result<ApprovalRequest, String> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let key = scope.map(|scope| scope.key(resources)).unwrap_or_default();
        let resource_json = serde_json::to_string(resources).map_err(|err| err.to_string())?;
        tx.execute(
            "INSERT OR IGNORE INTO tool_approval_requests_v2
             (id, agent, tool, arguments_hash, state, created_at, project, session, scope_key, resources, once_only)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                Uuid::new_v4().to_string(), agent, tool, arguments_hash,
                Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
                scope.and_then(|s| s.project), scope.and_then(|s| s.session), key, resource_json, once_only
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
        tx.commit().map_err(db_error)?;
        Ok(request)
    }

    pub fn approve(&self, id: &str) -> Result<ApprovalRequest, String> {
        self.approve_with(id, Remember::Once)
    }

    pub fn approve_with(&self, id: &str, remember: Remember) -> Result<ApprovalRequest, String> {
        self.resolve(id, "approved", remember)
    }

    pub fn deny(&self, id: &str) -> Result<ApprovalRequest, String> {
        self.resolve(id, "denied", Remember::Once)
    }

    fn resolve(
        &self,
        id: &str,
        state: &str,
        remember: Remember,
    ) -> Result<ApprovalRequest, String> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let request = tx
            .query_one(
                &format!(
                    "UPDATE tool_approval_requests_v2 SET state = ?2
                 WHERE id = ?1 AND state = 'pending' RETURNING {APPROVAL_COLUMNS}"
                ),
                params![id, state],
                read_approval,
            )
            .optional()
            .map_err(db_error)?
            .ok_or_else(|| format!("approval request {id} does not exist or is already final"))?;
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
                match set.evaluate_resource(
                    request.project.as_deref(),
                    &request.tool,
                    resource,
                    normalized.as_deref(),
                ) {
                    ToolPermission::Deny => {
                        return Err("the current policy denies this resource".into())
                    }
                    ToolPermission::Allow => continue,
                    ToolPermission::Ask => {}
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
            tx.execute(
                "UPDATE tool_approval_requests_v2 SET remembered = 1, consumed = 1 WHERE id = ?1",
                [id],
            )
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        Ok(request)
    }

    fn session_allows(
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
    fn take_decision(
        &self,
        id: &str,
        deadline: Instant,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<ApprovalDecision>, String> {
        loop {
            if cancelled() {
                return Ok(None);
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
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(250));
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
        "INSERT INTO tool_permission_sets (agent, policy_json) VALUES (?1, ?2)
                 ON CONFLICT(agent) DO UPDATE SET policy_json = excluded.policy_json",
        params![agent, policy_json],
    )
    .map_err(db_error)?;
    Ok(())
}

fn read_set(conn: &Connection, agent: &str) -> Result<PermissionSet, String> {
    let policy_json: Option<String> = conn
        .query_row(
            "SELECT policy_json FROM tool_permission_sets WHERE agent = ?1",
            [agent],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    match policy_json {
        Some(json) => {
            let set: PermissionSet =
                serde_json::from_str(&json).map_err(|error| error.to_string())?;
            set.validate()?;
            Ok(set)
        }
        None => Ok(PermissionSet::new(ToolPermission::Deny)),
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
    let mut remember_options = vec![Remember::Once];
    if !row.get::<_, bool>(10)?
        && !resources.is_empty()
        && resources.iter().all(|resource| !resource.is_empty())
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
        tool: row.get(2)?,
        arguments_hash: row.get(3)?,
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
    use crate::{
        platform::Platform,
        tools::{ToolContext, ToolServices},
        workspace::Workspace,
    };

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
                platform: Platform::AndroidLocal,
                ..Default::default()
            },
            board: None,
            journal: None,
        };
        let policy = CallPolicy {
            store: &store,
            scope: ApprovalScope {
                project: None,
                session: None,
                caller: "phone",
            },
            agent: "worker",
            ctx: &ctx,
            plan_read_only: true,
            ceilings: &[],
        };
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
            let result = policy.check_inherited(tool, &serde_json::json!({"command":"true"}), &[]);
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
            let check = policy
                .check_inherited(tool, &serde_json::json!({}), &[])
                .unwrap();
            assert!(!check.denied, "{tool}");
        }
        let policy = CallPolicy {
            plan_read_only: false,
            ..policy
        };
        assert!(
            !policy
                .check_inherited(
                    "attributed_edit",
                    &serde_json::json!({"path":"note.txt"}),
                    &[]
                )
                .unwrap()
                .denied
        );
    }
}
