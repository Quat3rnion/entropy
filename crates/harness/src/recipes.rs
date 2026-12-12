//! File-backed workflow definitions and immutable run snapshots.

mod runtime;

use crate::agents::AgentDefinition;
use crate::board::Card;
use crate::controller::Controller;
use crate::custom_commands::read_beneath;
use crate::model_routing::PhaseTarget;
use crate::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
use crate::types::revision_of;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) use runtime::{progress, run};

const FILE_LIMIT: usize = 64 * 1024;
const GRAPH_LIMIT: usize = 48;
const DEPTH_LIMIT: usize = 6;
const PROMPT_LIMIT: usize = 48 * 1024;
type Values = BTreeMap<String, Value>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecipePin {
    pub name: String,
    pub version: u64,
    pub hash: String,
    pub parameters: Values,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    name: String,
    version: u64,
    description: String,
    agent: String,
    prompt: String,
    #[serde(default)]
    parameters: BTreeMap<String, Parameter>,
    planner_model: Option<PhaseTarget>,
    editor_model: Option<PhaseTarget>,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    permissions: BTreeMap<String, ToolPermission>,
    environment: Option<String>,
    #[serde(default)]
    checks: BTreeMap<String, String>,
    #[serde(default)]
    steps: Vec<Step>,
    budget: Option<Budget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runbook: Option<crate::hosts::Runbook>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameter {
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(default)]
    choices: Vec<String>,
    default: Option<Value>,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    String,
    Number,
    Bool,
    Enum,
    Host,
    Secret,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Budget {
    limit_usd: f64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    id: String,
    prompt: Option<String>,
    recipe: Option<String>,
    #[serde(default)]
    parameters: Values,
    #[serde(default)]
    parallel: Vec<Step>,
    #[serde(default)]
    approval: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub(crate) pin: RecipePin,
    root: Node,
    // A descendant may tighten the run's shared aggregate allowance.
    pub(crate) limit_usd: Option<f64>,
}

impl Snapshot {
    pub(crate) fn visit_agents(
        &self,
        mut visit: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        fn visit_node(
            node: &Node,
            visit: &mut impl FnMut(&str) -> Result<(), String>,
        ) -> Result<(), String> {
            visit(&node.recipe.agent)?;
            node.children
                .values()
                .try_for_each(|child| visit_node(child, visit))
        }
        visit_node(&self.root, &mut visit)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Node {
    recipe: Recipe,
    pin: RecipePin,
    children: BTreeMap<String, Node>,
}

#[derive(Default, Serialize)]
struct References {
    hosts: Vec<String>,
    secrets: Vec<String>,
}

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn project_dir(c: &Controller, project: &str) -> Result<Option<PathBuf>, String> {
    c.workspace_root(&c.board.project(project).map_err(error)?)
}

fn references(c: &Controller, project: &str) -> Result<References, String> {
    c.board.project(project).map_err(error)?;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Hosts {
        hosts: Vec<String>,
    }
    let path = PathBuf::from(format!("recipe-hosts/{project}.toml"));
    let hosts = if c.dir.join(&path).symlink_metadata().is_ok() {
        let hosts: Hosts = toml::from_str(&read_beneath(&c.dir, &path, FILE_LIMIT, true)?)
            .map_err(|_| "Invalid controller recipe host list".to_string())?;
        if hosts.hosts.len() > 128 || hosts.hosts.iter().any(|h| !reference_ok(h)) {
            return Err("Invalid controller recipe host list".into());
        }
        hosts.hosts
    } else {
        Vec::new()
    };
    Ok(References {
        hosts,
        secrets: c.secrets.named_refs(project)?,
    })
}

fn reference_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn roots(
    c: &Controller,
    project: &str,
) -> Result<Vec<(PathBuf, &'static str, &'static str)>, String> {
    let mut roots = vec![(c.dir.clone(), "recipes", "library")];
    if let Some(dir) = project_dir(c, project)? {
        roots.push((dir, ".entropy/recipes", "project"));
    }
    Ok(roots)
}

fn sources(
    c: &Controller,
    project: &str,
) -> Result<BTreeMap<String, (PathBuf, PathBuf, &'static str)>, String> {
    let mut names = BTreeMap::new();
    for (root, folder, origin) in roots(c, project)? {
        let mut directory = root.clone();
        if !folder.split('/').all(|part| {
            directory.push(part);
            directory.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        }) {
            continue;
        }
        for entry in fs::read_dir(directory).map_err(error)? {
            let entry = entry.map_err(error)?;
            if !entry.file_type().map_err(error)?.is_file() {
                continue;
            }
            let file = entry.file_name();
            let Some(name) = file
                .to_str()
                .and_then(|s| s.strip_suffix(".toml"))
                .filter(|s| name_ok(s))
            else {
                continue;
            };
            if !names.contains_key(name) && names.len() >= 256 {
                return Err("More than 256 recipes are visible in this project".into());
            }
            names.insert(
                name.to_owned(),
                (root.clone(), Path::new(folder).join(file), origin),
            );
        }
    }
    Ok(names)
}

fn agent(c: &Controller, project: &str, name: &str) -> Result<AgentDefinition, String> {
    let global = c.agents.global()?;
    if name == global.name {
        return Ok(global);
    }
    c.agents
        .resolve(name, project)?
        .ok_or_else(|| format!("Unknown agent profile: {name}"))
}

fn authority(c: &Controller, project: &str, recipe: &Recipe) -> Result<AgentDefinition, String> {
    let agent = agent(c, project, &recipe.agent)?;
    validate_authority(c, project, recipe, &agent)?;
    Ok(agent)
}

fn validate_authority(
    c: &Controller,
    project: &str,
    recipe: &Recipe,
    agent: &AgentDefinition,
) -> Result<(), String> {
    let base = c.permissions.get(&agent.name)?;
    let registry = crate::tools::ToolRegistry::for_platform(c.platform);
    let names = registry.names();
    let mut seen = BTreeSet::new();
    for tool in &recipe.tools {
        c.platform.check_tool(tool)?;
        // These tools can start independent work, outside a recipe's ceiling
        // and budget, or change its trust settings.
        if matches!(
            tool.as_str(),
            "task" | "delegate" | "schedule" | "forge_wait" | "skill_manage"
        ) || !names.contains(&tool.as_str())
            || !seen.insert(tool)
        {
            return Err(format!("Tool cannot be listed in a recipe: {tool}"));
        }
        if (!agent.tool_allow.is_empty() && !agent.tool_allow.contains(tool))
            || !base.advertises(project, tool)
        {
            return Err(format!(
                "Tool {tool} would widen project or agent permissions"
            ));
        }
    }
    for (tool, permission) in &recipe.permissions {
        if !seen.contains(tool) || !base.accepts_ceiling(project, tool, *permission) {
            return Err(format!(
                "Permission for {tool} would widen project or agent permissions"
            ));
        }
    }
    if !c.on_phone()
        && recipe.checks.values().any(|s| !s.trim().is_empty())
        && (!seen.iter().any(|tool| tool.as_str() == "managed_shell")
            || recipe.permissions.get("managed_shell") == Some(&ToolPermission::Deny))
    {
        return Err("Recipe checks require managed_shell in tools with a usable permission".into());
    }
    c.validate_phase_targets(
        Some(project),
        recipe.planner_model.iter().chain(&recipe.editor_model),
    )
}

fn ceiling(recipe: &Recipe) -> PermissionSet {
    let mut set = PermissionSet::new(ToolPermission::Deny);
    set.rules.extend(recipe.tools.iter().map(|tool| {
        ToolRule::legacy(
            tool,
            recipe
                .permissions
                .get(tool)
                .copied()
                .unwrap_or(ToolPermission::Allow),
        )
    }));
    set
}

fn parse(c: &Controller, project: &str, text: &str) -> Result<Recipe, String> {
    if text.len() > FILE_LIMIT {
        return Err("Recipe exceeds 64 KiB".into());
    }
    // Do not echo a parser's whole input line into logs and API errors.
    let recipe: Recipe =
        toml::from_str(text).map_err(|e| format!("Invalid recipe TOML: {}", e.message()))?;
    if !name_ok(&recipe.name)
        || matches!(
            recipe.name.as_str(),
            "references" | "schedules" | "validate"
        )
        || recipe.version == 0
        || recipe.version > i64::MAX as u64
        || recipe.description.trim().is_empty()
        || recipe.description.len() > 1024
        || recipe.environment.as_ref().is_some_and(|name| {
            name.trim().is_empty()
                || name.chars().count() > 100
                || name.chars().any(char::is_control)
        })
        || recipe
            .budget
            .as_ref()
            .is_some_and(|b| !b.limit_usd.is_finite() || b.limit_usd < 0.0)
        || recipe.parameters.len() > 32
        || recipe.checks.len() > 16
    {
        return Err(
            "Invalid recipe name, version, description, environment, budget, or list size".into(),
        );
    }
    if let Some(runbook) = &recipe.runbook {
        if recipe.agent != "orchestrator"
            || !recipe.prompt.is_empty()
            || !recipe.parameters.is_empty()
            || recipe.planner_model.is_some()
            || recipe.editor_model.is_some()
            || !recipe.tools.is_empty()
            || !recipe.permissions.is_empty()
            || recipe.environment.is_some()
            || !recipe.steps.is_empty()
            || !recipe.checks.is_empty()
            || recipe.budget.is_some()
        {
            return Err("A host runbook can only contain typed runbook steps.".into());
        }
        runbook.validate()?;
        return Ok(recipe);
    }
    for (name, parameter) in &recipe.parameters {
        if !name_ok(name)
            || (parameter.kind == Kind::Enum) == parameter.choices.is_empty()
            || parameter.choices.len() > 128
            || parameter
                .choices
                .iter()
                .any(|s| s.is_empty() || s.len() > 256)
            || parameter.choices.iter().collect::<BTreeSet<_>>().len() != parameter.choices.len()
            || (matches!(parameter.kind, Kind::Secret | Kind::Host) && parameter.default.is_some())
        {
            return Err(format!("Invalid parameter definition: {name}"));
        }
        if let Some(default) = &parameter.default {
            parameter.check(name, default, &References::default())?;
        }
    }
    validate_template(&recipe.prompt, &recipe.parameters)?;
    for (name, command) in &recipe.checks {
        if !name_ok(name)
            || command.len() > 4096
            || command.contains(['\0'])
            || command.contains("{{")
        {
            return Err(format!(
                "Invalid check {name}: check commands are literal, not templates"
            ));
        }
    }
    validate_steps(&recipe.steps, &recipe.parameters, false)?;
    authority(c, project, &recipe)?;
    Ok(recipe)
}

fn validate_steps(
    steps: &[Step],
    parameters: &BTreeMap<String, Parameter>,
    parallel: bool,
) -> Result<(), String> {
    if steps.len() > if parallel { 8 } else { 16 } {
        return Err("Too many steps in a recipe group".into());
    }
    let mut ids = BTreeSet::new();
    for step in steps {
        if !name_ok(&step.id)
            || step.id == "prompt"
            || !ids.insert(&step.id)
            || usize::from(step.prompt.is_some())
                + usize::from(step.recipe.is_some())
                + usize::from(!step.parallel.is_empty())
                != 1
            || (step.recipe.is_none() && !step.parameters.is_empty())
            || (parallel && (step.approval || !step.parallel.is_empty()))
        {
            return Err(format!("Invalid or duplicate recipe step: {}", step.id));
        }
        if let Some(prompt) = &step.prompt {
            validate_template(prompt, parameters)?;
        }
        if let Some(name) = &step.recipe {
            if !name_ok(name) || step.parameters.len() > 32 {
                return Err(format!("Invalid sub-recipe reference: {name}"));
            }
            for value in step.parameters.values() {
                if let Some(template) = value.as_str().filter(|s| s.contains("{{")) {
                    let name = template
                        .strip_prefix("{{")
                        .and_then(|s| s.strip_suffix("}}"))
                        .map(str::trim)
                        .filter(|name| parameters.contains_key(*name));
                    if name.is_none() {
                        return Err(
                            "A sub-recipe binding must use one complete parameter reference".into(),
                        );
                    }
                }
            }
        }
        validate_steps(&step.parallel, parameters, true)?;
    }
    Ok(())
}

fn substitute(
    template: &str,
    mut resolve: impl FnMut(&str) -> Result<String, String>,
) -> Result<String, String> {
    let mut remaining = template;
    let mut text = String::new();
    while let Some((before, after)) = remaining.split_once("{{") {
        let (name, rest) = after.split_once("}}").ok_or("Unclosed recipe parameter")?;
        text.push_str(before);
        text.push_str(&resolve(name.trim())?);
        if text.len() > PROMPT_LIMIT {
            return Err("Rendered recipe prompt exceeds 48 KiB".into());
        }
        remaining = rest;
    }
    text.push_str(remaining);
    if text.len() > PROMPT_LIMIT {
        return Err("Rendered recipe prompt exceeds 48 KiB".into());
    }
    Ok(text)
}

fn validate_template(prompt: &str, parameters: &BTreeMap<String, Parameter>) -> Result<(), String> {
    if prompt.trim().is_empty() || prompt.len() > PROMPT_LIMIT || prompt.contains('\0') {
        return Err("A recipe prompt must be 1 to 49152 bytes".into());
    }
    substitute(prompt, |name| {
        parameters
            .contains_key(name)
            .then(String::new)
            .ok_or_else(|| format!("Unknown recipe parameter: {name}"))
    })?;
    Ok(())
}

impl Parameter {
    fn check(&self, name: &str, value: &Value, choices: &References) -> Result<(), String> {
        let string = value
            .as_str()
            .filter(|s| !s.contains('\0') && s.len() <= 4096);
        let contains =
            |items: &[String]| string.is_some_and(|s| items.iter().any(|item| item == s));
        let valid = match self.kind {
            Kind::String => string.is_some(),
            Kind::Number => value.as_f64().is_some_and(f64::is_finite),
            Kind::Bool => value.is_boolean(),
            Kind::Enum => contains(&self.choices),
            Kind::Host => contains(&choices.hosts),
            Kind::Secret => contains(&choices.secrets),
        };
        valid
            .then_some(())
            .ok_or_else(|| format!("Invalid value for recipe parameter {name}"))
    }
}

fn bind(recipe: &Recipe, mut input: Values, refs: &References) -> Result<Values, String> {
    if let Some(name) = input
        .keys()
        .find(|name| !recipe.parameters.contains_key(*name))
    {
        return Err(format!("Unknown recipe parameter: {name}"));
    }
    for (name, parameter) in &recipe.parameters {
        let value = input
            .get(name)
            .or(parameter.default.as_ref())
            .ok_or_else(|| format!("Recipe parameter is required: {name}"))?;
        parameter.check(name, value, refs)?;
        if !input.contains_key(name) {
            input.insert(name.clone(), value.clone());
        }
    }
    Ok(input)
}

struct Catalog<'a> {
    c: &'a Controller,
    project: &'a str,
    files: BTreeMap<String, (PathBuf, PathBuf, &'static str)>,
    refs: References,
}

impl<'a> Catalog<'a> {
    fn new(c: &'a Controller, project: &'a str) -> Result<Self, String> {
        Ok(Self {
            c,
            project,
            files: sources(c, project)?,
            refs: references(c, project)?,
        })
    }

    fn load(&self, name: &str) -> Result<(Recipe, String, &'static str), String> {
        let (text, origin) = match self.files.get(name) {
            Some((root, path, origin)) => (read_beneath(root, path, FILE_LIMIT, true)?, *origin),
            None => (
                sample(name).ok_or("No recipe with that name")?.to_owned(),
                "bundled",
            ),
        };
        let recipe = parse(self.c, self.project, &text)?;
        if recipe.name != name {
            return Err("Recipe name must match its file name".into());
        }
        if origin == "project" && recipe.runbook.is_some() {
            return Err("Only controller-library or bundled recipes may run on a host.".into());
        }
        Ok((recipe, text, origin))
    }

    fn pin(&self, name: &str, values: Values) -> Result<Snapshot, String> {
        let mut remaining = GRAPH_LIMIT;
        let root = self.node(name, values, &mut Vec::new(), &mut remaining)?;
        let limit_usd = root.limit();
        Ok(Snapshot {
            pin: root.pin.clone(),
            root,
            limit_usd,
        })
    }

    fn node(
        &self,
        name: &str,
        input: Values,
        stack: &mut Vec<String>,
        remaining: &mut usize,
    ) -> Result<Node, String> {
        if stack.len() >= DEPTH_LIMIT || stack.iter().any(|n| n == name) || *remaining == 0 {
            return Err(format!("Recipe cycle or graph limit reached at {name}"));
        }
        let (recipe, text, _) = self.load(name)?;
        if recipe.runbook.is_some() {
            return Err("Start host runbooks from the Hosts page or the runbook tool.".into());
        }
        let parameters = bind(&recipe, input, &self.refs)?;
        let pin = RecipePin {
            name: name.into(),
            version: recipe.version,
            hash: revision_of(text.as_bytes()),
            parameters,
        };
        stack.push(name.into());
        *remaining -= 1;
        let mut children = BTreeMap::new();
        for step in &recipe.steps {
            if step.parallel.is_empty() {
                self.member(
                    &pin,
                    &recipe,
                    step,
                    &step.id,
                    stack,
                    remaining,
                    &mut children,
                )?;
            } else {
                for member in &step.parallel {
                    self.member(
                        &pin,
                        &recipe,
                        member,
                        &format!("{}/{}", step.id, member.id),
                        stack,
                        remaining,
                        &mut children,
                    )?;
                }
            }
        }
        stack.pop();
        let node = Node {
            recipe,
            pin,
            children,
        };
        node.render(&node.recipe.prompt)?;
        Ok(node)
    }

    #[allow(clippy::too_many_arguments)]
    fn member(
        &self,
        parent: &RecipePin,
        recipe: &Recipe,
        step: &Step,
        key: &str,
        stack: &mut Vec<String>,
        remaining: &mut usize,
        children: &mut BTreeMap<String, Node>,
    ) -> Result<(), String> {
        *remaining = remaining
            .checked_sub(1)
            .ok_or("Recipe graph limit reached")?;
        if let Some(prompt) = &step.prompt {
            substitute(prompt, |name| render_value(&parent.parameters, name))?;
        }
        if let Some(name) = &step.recipe {
            let input = step
                .parameters
                .iter()
                .map(|(key, value)| {
                    let value = value
                        .as_str()
                        .and_then(|s| s.strip_prefix("{{"))
                        .and_then(|s| s.strip_suffix("}}"))
                        .map(|s| &parent.parameters[s.trim()])
                        .unwrap_or(value);
                    (key.clone(), value.clone())
                })
                .collect();
            let child = self.node(name, input, stack, remaining)?;
            if child.recipe.tools.iter().any(|tool| {
                !recipe.tools.contains(tool)
                    || (recipe.permissions.get(tool) == Some(&ToolPermission::Deny)
                        && child.recipe.permissions.get(tool) != Some(&ToolPermission::Deny))
                    || (recipe.permissions.get(tool) == Some(&ToolPermission::Ask)
                        && child.recipe.permissions.get(tool) == Some(&ToolPermission::Allow))
            }) {
                return Err(format!(
                    "Sub-recipe {name} would widen its parent's permissions"
                ));
            }
            children.insert(key.into(), child);
        }
        Ok(())
    }
}

impl Node {
    fn render(&self, template: &str) -> Result<String, String> {
        substitute(template, |name| render_value(&self.pin.parameters, name))
    }

    fn limit(&self) -> Option<f64> {
        self.recipe
            .budget
            .iter()
            .map(|b| b.limit_usd)
            .chain(self.children.values().filter_map(Self::limit))
            .reduce(f64::min)
    }

    fn revalidate(&self, catalog: &Catalog<'_>) -> Result<(), String> {
        authority(catalog.c, catalog.project, &self.recipe)?;
        bind(&self.recipe, self.pin.parameters.clone(), &catalog.refs)?;
        if let Some(name) = &self.recipe.environment {
            catalog.c.recipe_environment_id(catalog.project, name)?;
        }
        self.children
            .values()
            .try_for_each(|child| child.revalidate(catalog))
    }
}

fn render_value(parameters: &Values, name: &str) -> Result<String, String> {
    let value = parameters
        .get(name)
        .ok_or("Missing pinned recipe parameter")?;
    Ok(value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string()))
}

pub(crate) fn list(c: &Controller, project: &str) -> Result<Value, String> {
    let catalog = Catalog::new(c, project)?;
    let names: BTreeSet<_> = catalog
        .files
        .keys()
        .map(String::as_str)
        .chain(SAMPLES.iter().map(|(name, _)| *name))
        .collect();
    let recipes: Vec<_> = names.into_iter().map(|name| match catalog.load(name) {
            Ok((recipe, text, origin)) => json!({
                "name":name, "version":recipe.version, "description":recipe.description,
                "hash":revision_of(text.as_bytes()), "origin":origin, "runbook":recipe.runbook.is_some(),
            }),
            Err(error) => json!({"name":name, "origin":catalog.files.get(name).map(|f| f.2), "error":error}),
        })
        .collect();
    Ok(json!({"recipes": recipes}))
}

const SAMPLES: &[(&str, &str)] = &[
    ("apt-upgrade", include_str!("hosts/sample/apt-upgrade.toml")),
    (
        "compose-update",
        include_str!("hosts/sample/compose-update.toml"),
    ),
];

fn sample(name: &str) -> Option<&'static str> {
    SAMPLES
        .iter()
        .find_map(|(id, src)| (*id == name).then_some(*src))
}

/// Host authority is never resolved through the project checkout.
pub(crate) fn runbook_pin(
    c: &Controller,
    project: &str,
    name: &str,
    host: Option<&str>,
) -> Result<Snapshot, String> {
    if !name_ok(name) {
        return Err("Invalid runbook name.".into());
    }
    let folder = c.dir.join("recipes");
    let path = PathBuf::from(format!("recipes/{name}.toml"));
    let text = if folder.symlink_metadata().is_ok() && c.dir.join(&path).symlink_metadata().is_ok()
    {
        read_beneath(&c.dir, &path, FILE_LIMIT, true)?
    } else {
        sample(name)
            .ok_or("No controller runbook with that name.")?
            .to_owned()
    };
    let recipe = parse(c, project, &text)?;
    if recipe.name != name || recipe.runbook.is_none() {
        return Err("Select a typed controller runbook.".into());
    }
    let pin = RecipePin {
        name: name.into(),
        version: recipe.version,
        hash: revision_of(text.as_bytes()),
        parameters: host
            .map(|host| BTreeMap::from([("host".into(), json!(host))]))
            .unwrap_or_default(),
    };
    Ok(Snapshot {
        pin: pin.clone(),
        root: Node {
            recipe,
            pin,
            children: BTreeMap::new(),
        },
        limit_usd: None,
    })
}

impl Snapshot {
    pub(crate) fn runbook(&self) -> Option<&crate::hosts::Runbook> {
        self.root.recipe.runbook.as_ref()
    }
}

pub(crate) fn runbook_catalog(c: &Controller, project: &str) -> Result<Value, String> {
    c.board.project(project).map_err(error)?;
    let mut names: BTreeSet<String> = SAMPLES.iter().map(|(name, _)| (*name).into()).collect();
    let dir = c.dir.join("recipes");
    if dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        for entry in fs::read_dir(dir).map_err(error)? {
            let entry = entry.map_err(error)?;
            if entry.file_type().map_err(error)?.is_file() {
                if let Some(name) = entry
                    .file_name()
                    .to_str()
                    .and_then(|f| f.strip_suffix(".toml"))
                    .filter(|n| name_ok(n))
                {
                    names.insert(name.into());
                }
            }
        }
    }
    Ok(json!(names
        .into_iter()
        .filter_map(|name| {
            let snap = runbook_pin(c, project, &name, None).ok()?;
            Some(
                json!({"name":name,"version":snap.pin.version,"hash":snap.pin.hash,
            "description":snap.root.recipe.description}),
            )
        })
        .collect::<Vec<_>>()))
}

pub(crate) fn detail(c: &Controller, project: &str, name: &str) -> Result<Value, String> {
    let catalog = Catalog::new(c, project)?;
    let (recipe, text, origin) = catalog.load(name)?;
    Ok(json!({"recipe":recipe,"source":text,"hash":revision_of(text.as_bytes()),"origin":origin}))
}

pub(crate) fn validate(c: &Controller, project: &str, text: &str) -> Result<Value, String> {
    c.board.project(project).map_err(error)?;
    let recipe = parse(c, project, text)?;
    Ok(json!({"recipe":recipe,"hash":revision_of(text.as_bytes())}))
}

pub(crate) fn save(c: &Controller, project: &str, name: &str, text: &str) -> Result<Value, String> {
    c.board.project(project).map_err(error)?;
    let recipe = parse(c, project, text)?;
    if recipe.name != name {
        return Err("Recipe name must match the selected recipe".into());
    }
    store(c, recipe, text, false)
}

pub(crate) fn create(c: &Controller, project: &str, text: &str) -> Result<Value, String> {
    c.board.project(project).map_err(error)?;
    store(c, parse(c, project, text)?, text, true)
}

pub(crate) fn reference_view(c: &Controller, project: &str) -> Result<Value, String> {
    Ok(json!(references(c, project)?))
}

fn store(c: &Controller, recipe: Recipe, text: &str, create: bool) -> Result<Value, String> {
    // The state directory is controller-owned; serialize edits across requests.
    static EDIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = EDIT.lock().map_err(error)?;
    let dir = c.dir.join("recipes");
    fs::create_dir_all(&dir).map_err(error)?;
    if !dir.symlink_metadata().map_err(error)?.is_dir() {
        return Err("The controller recipe directory cannot be a symlink".into());
    }
    let file = format!("{}.toml", recipe.name);
    let path = dir.join(&file);
    if path.symlink_metadata().is_ok() {
        if create {
            return Err("A library recipe with that name already exists.".into());
        }
        let prior = read_beneath(&dir, Path::new(&file), FILE_LIMIT, true)?;
        let prior: Recipe =
            toml::from_str(&prior).map_err(|_| "Cannot version the existing library recipe")?;
        if recipe.version <= prior.version {
            return Err("Increase the version to save a library recipe edit".into());
        }
    } else if !create {
        return Err("Only existing library recipes can be edited here".into());
    }
    let staging = dir.join(format!(".recipe-{}", uuid::Uuid::new_v4()));
    let write = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&staging, path)?;
        fs::File::open(&dir)?.sync_all()?;
        Ok(())
    })();
    if write.is_err() {
        let _ = fs::remove_file(staging);
    }
    write.map_err(error)?;
    Ok(json!({"recipe":recipe,"origin":"library","hash":revision_of(text.as_bytes())}))
}

pub(crate) fn prepare(
    c: &Controller,
    project: &str,
    name: &str,
    input: Values,
) -> Result<Snapshot, String> {
    Catalog::new(c, project)?.pin(name, input)
}

pub(crate) fn parameters(value: Option<Value>) -> Result<Values, String> {
    value
        .map(|v| serde_json::from_value(v).map_err(error))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(crate) fn enqueue(
    c: &Controller,
    project: &str,
    snapshot: &Snapshot,
    id: Option<&str>,
) -> Result<Card, String> {
    c.agents.with_definition_bindings(|| {
        snapshot.visit_agents(|name| agent(c, project, name).map(|_| ()))?;
        c.board
            .create_recipe_card(id, project, snapshot, &snapshot.root.recipe.description)
            .map_err(error)
    })
}

pub(crate) fn from_chat(c: &Controller, project: &str, input: &str) -> Result<Card, String> {
    let (name, raw) = input
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((input.trim(), ""));
    if !name_ok(name) {
        return Err("Use /recipe NAME with an optional JSON parameter object".into());
    }
    let values = if raw.trim().is_empty() {
        Values::new()
    } else {
        serde_json::from_str(raw).map_err(|_| "Use a JSON object after the recipe name")?
    };
    let snapshot = prepare(c, project, name, values)?;
    enqueue(c, project, &snapshot, None)
}

pub(crate) fn schedule(
    c: &Controller,
    project: &str,
    name: &str,
    input: Values,
    kind: crate::scheduler::ScheduleKind,
) -> Result<crate::scheduler::Schedule, String> {
    schedule_prepared(c, project, &prepare(c, project, name, input)?, kind)
}

/// Create a schedule from an already reviewed snapshot. The caller must have
/// checked that the snapshot matches the revision the user reviewed.
pub(crate) fn schedule_prepared(
    c: &Controller,
    project: &str,
    snapshot: &Snapshot,
    kind: crate::scheduler::ScheduleKind,
) -> Result<crate::scheduler::Schedule, String> {
    if matches!(
        kind,
        crate::scheduler::ScheduleKind::Interval { seconds: 0 }
    ) {
        return Err("A recipe schedule needs a positive interval".into());
    }
    let fingerprint = fingerprint(snapshot)?;
    c.agents.with_definition_bindings(|| {
        // Record the reviewed agent bindings on the schedule so deletion
        // checks never need to reload the recipe file.
        let mut recipe_agents: Vec<String> = Vec::new();
        snapshot.visit_agents(|name| {
            agent(c, project, name).map(|_| ())?;
            if !recipe_agents.iter().any(|seen| seen.as_str() == name) {
                recipe_agents.push(name.to_string());
            }
            Ok(())
        })?;
        c.schedules.create_recipe(
            project,
            snapshot.pin.name.as_str(),
            snapshot.pin.parameters.clone(),
            fingerprint,
            recipe_agents,
            kind,
            chrono::Utc::now(),
        )
    })
}

fn fingerprint(snapshot: &Snapshot) -> Result<String, String> {
    serde_json::to_vec(snapshot)
        .map(|bytes| revision_of(&bytes))
        .map_err(error)
}

pub(crate) fn fire(
    c: &Controller,
    snapshot: &crate::scheduler::Schedule,
    due: bool,
) -> Result<crate::controller::ScheduleRun, String> {
    use crate::scheduler::{ScheduleStore, ScheduleTarget};
    let ScheduleTarget::Recipe {
        name,
        parameters,
        fingerprint: expected,
        ..
    } = &snapshot.target
    else {
        return Err("Not a recipe schedule".into());
    };
    let now = chrono::Utc::now();
    let report = |ok, detail| crate::controller::ScheduleRun {
        schedule_id: snapshot.id.clone(),
        target: format!("recipe:{name}"),
        at: now,
        ok,
        detail,
    };
    // Advance before effects and coalesce missed slots, as with goal heartbeats.
    let id = {
        let mut conn = c.schedules.lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(error)?;
        let current = ScheduleStore::get_in(&tx, &snapshot.id)?.ok_or("No recipe schedule")?;
        if current.next_at != snapshot.next_at
            || (due && (!current.enabled || current.next_at > now))
        {
            return Ok(report(false, "Recipe schedule is no longer due".into()));
        }
        let key = crate::effect::effect_key(&[
            "recipe-schedule",
            &current.id,
            &current.next_at.to_rfc3339(),
        ]);
        ScheduleStore::mark_run_in(&tx, &current.id, now)?;
        tx.commit().map_err(error)?;
        format!("card-{}", &key[..32])
    };
    let result = (|| {
        let pinned = prepare(c, &snapshot.project_id, name, parameters.clone())?;
        if &fingerprint(&pinned)? != expected {
            return Err("The recipe or a sub-recipe changed. Create a new schedule after reviewing the change.".into());
        }
        let card = enqueue(c, &snapshot.project_id, &pinned, Some(&id))?;
        let outcome = crate::card_run::run_card(c, &card.id, &Default::default())?;
        // A shared checkout in use is a wait: the recipe card retries itself.
        if outcome.status == "waiting_for_checkout" {
            return Ok(report(
                false,
                format!(
                    "deferred: {}",
                    outcome
                        .error
                        .as_deref()
                        .unwrap_or("waiting for the shared checkout")
                ),
            ));
        }
        Ok::<_, String>(report(
            matches!(
                outcome.status.as_str(),
                "review" | "plan_ready" | "waiting_on_model" | "waiting_for_capacity"
            ),
            format!(
                "{}: {}{}",
                card.id,
                outcome.status,
                outcome.error.map_or(String::new(), |e| format!(": {e}"))
            ),
        ))
    })();
    let report = result.unwrap_or_else(|error| report(false, error));
    let _ = c.notifications.append(
        crate::notifications::NotificationKind::Dispatched,
        if report.ok {
            "Recipe schedule ran"
        } else if report.detail.starts_with("deferred:") {
            "Recipe schedule waiting"
        } else {
            "Recipe schedule failed"
        },
        &report.detail,
        Some(&id),
        Some(&snapshot.id),
    );
    Ok(report)
}
