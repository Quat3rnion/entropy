//! Parent ownership, delegated file scope, and accepted interface revisions.

use crate::attribution::Delta;
use crate::board::{Board, Card, CardStatus};
use crate::budget::{Budget, BudgetLedger};
use crate::types::{revision_of, FileClaim, Revision};
use crate::workspace::Workspace;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::Duration;

const CHILD_MARKER: &str = "entropy:delegated-child:v1\n";
const ASSIGNED_MARKER: &str = "entropy:assigned-child:v1\n";

/// Identify a delegated card without opening delegation metadata.
/// The caller must supply a card loaded from the trusted board.
pub fn is_delegated(card: &Card) -> bool {
    has_card_marker(&card.body)
}

pub(crate) fn has_card_marker(body: &str) -> bool {
    body.starts_with(CHILD_MARKER) || body.starts_with(ASSIGNED_MARKER)
}

pub(crate) fn card_description(card: &Card) -> &str {
    card.body
        .strip_prefix(ASSIGNED_MARKER)
        .unwrap_or(&card.body)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub parent_id: Option<String>,
    pub children: Vec<AssignmentSpec>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssignmentSpec {
    pub title: String,
    pub goal: String,
    pub deliverable: String,
    pub owner: String,
    #[serde(default)]
    pub files: Vec<String>,
    pub tool_allow: Option<Vec<String>>,
    pub budget: Option<Budget>,
}

use crate::controller::Controller;
use crate::tool_permissions::{PermissionSet, ToolPermission};

/// Only tools that cannot bypass the assignment can be inherited. In
/// particular, raw execution, a second agent, and publication cannot act
/// as a proxy for the child.
const CHILD_TOOLS: &[&str] = &[
    "attributed_edit",
    "board_inspect",
    "glob",
    "grep",
    "read",
    "symbol_navigation",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct AssignmentRecord {
    pub parent_id: String,
    pub spec: AssignmentSpec,
    pub tools: Vec<String>,
    pub ceilings: Vec<PermissionSet>,
    pub budget: Budget,
}

impl AssignmentRecord {
    pub fn make_card(&self, parent: &Card) -> Card {
        Card {
            owner_profile: parent.owner_profile.clone(),
            id: format!("card-{}", uuid::Uuid::new_v4()),
            project_id: parent.project_id.clone(),
            title: self.spec.title.clone(),
            body: format!(
                "{ASSIGNED_MARKER}{}\n\nDeliverable: {}\nOwner: {}\nFiles: {}",
                self.spec.goal,
                self.spec.deliverable,
                self.spec.owner,
                if self.spec.files.is_empty() {
                    "none".into()
                } else {
                    self.spec.files.join(", ")
                }
            ),
            status: CardStatus::Draft,
            priority: parent.priority,
            dependencies: vec![],
            plan: None,
            recipe: None,
            created_at: chrono::Utc::now(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Deliverable {
    pub summary: String,
    pub deltas: Vec<Delta>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct PausedCheckout {
    pub repo: std::path::PathBuf,
    pub root: std::path::PathBuf,
    pub deltas: Vec<Delta>,
}

pub(crate) struct ChildCard {
    pub card: Card,
    pub assignment: AssignmentRecord,
    pub result: Option<Deliverable>,
}

impl ChildCard {
    pub fn view(&self) -> serde_json::Value {
        serde_json::json!({
            "card_id": self.card.id, "parent_id": self.assignment.parent_id,
            "title": self.card.title, "status": self.card.status, "owner": self.assignment.spec.owner,
            "goal": self.assignment.spec.goal, "deliverable": self.assignment.spec.deliverable,
            "files": self.assignment.spec.files,
        })
    }
}

fn card_budget(controller: &Controller, parent: &str) -> Result<Budget, String> {
    match controller.budgets.budget(parent) {
        Ok(budget) => Ok(budget),
        Err(crate::budget::BudgetError::NotFound(_)) => Ok(Budget::boundless()),
        Err(err) => Err(error(err)),
    }
}

fn budget_within(child: &Budget, parent: &Budget) -> bool {
    fn within<T: Ord>(requested: Option<T>, cap: Option<T>) -> bool {
        cap.is_none_or(|limit| requested.is_some_and(|value| value <= limit))
    }
    if !child.bounded {
        return !parent.bounded && *child == Budget::boundless();
    }
    within(child.max_duration_secs, parent.max_duration_secs)
        && within(child.max_calls, parent.max_calls)
        && within(child.max_retries, parent.max_retries)
}

fn worker_policy(controller: &Controller, worker: &str) -> Result<PermissionSet, String> {
    if worker == "worker" && !controller.permissions.saved(worker)? {
        // This is also the default used by an ordinary card run.
        return Ok(PermissionSet::new(ToolPermission::Allow));
    }
    controller.permissions.get(worker)
}

pub(crate) fn split(
    controller: &Controller,
    parent_id: &str,
    project: Option<&str>,
    caller: Option<(&str, &[String])>,
    root: Option<&Path>,
    request: Request,
) -> Result<Vec<serde_json::Value>, String> {
    let parent = controller.board.card(parent_id).map_err(error)?;
    if parent.recipe.is_some() {
        return Err("Recipe cards use their pinned steps, not delegated cards.".into());
    }
    if project.is_some_and(|id| id != parent.project_id)
        || request
            .parent_id
            .as_deref()
            .is_some_and(|id| id != parent_id)
    {
        return Err(
            "The parent card must be in this project and match the current card run.".into(),
        );
    }
    if !(1..=12).contains(&request.children.len()) {
        return Err("Provide 1 to 12 child cards.".into());
    }
    let serialized = serde_json::to_string(&request.children).map_err(error)?;
    let key = crate::effect::effect_key(&["delegate-v1", parent_id, &serialized]);
    let existing = controller.board.delegation_batch(&key).map_err(error)?;
    let ids = if let Some(ids) = &existing {
        ids.clone()
    } else {
        let mut ceilings = vec![worker_policy(controller, "worker")?];
        let mut allowlists = Vec::new();
        if let Some(override_) = controller.overrides.get(parent_id).map_err(error)? {
            allowlists.extend(override_.tool_allow);
        }
        if let Some((agent, allow)) = caller {
            ceilings.push(worker_policy(controller, agent)?);
            if !allow.is_empty() {
                allowlists.push(allow.to_vec());
            }
        }
        let cap = card_budget(controller, parent_id)?;
        let enrolled = controller
            .board
            .project(&parent.project_id)
            .map_err(error)?
            .directory;
        let project_root = enrolled.as_deref().map(Path::new);
        if let Some(path) =
            project_root.filter(|path| path.is_dir() && !crate::folder_mode::has_git_base(path))
        {
            return Err(crate::folder_mode::needs_git(
                "Delegation to child cards",
                path,
            ));
        }
        let assignment_root = root.or(project_root);
        let mut assignments = Vec::new();
        for spec in request.children {
            if [
                (&spec.title, 160),
                (&spec.goal, 8000),
                (&spec.deliverable, 2000),
            ]
            .into_iter()
            .any(|(text, max)| text.trim().is_empty() || text.chars().count() > max)
            {
                return Err(
                    "Each child needs a title, goal, and deliverable within the form limits."
                        .into(),
                );
            }
            let owner = controller
                .agents
                .resolve(&spec.owner, &parent.project_id)?
                .ok_or_else(|| format!("No agent profile named {} in this project.", spec.owner))?;
            if spec.files.len() > 128 {
                return Err("A child can claim at most 128 files.".into());
            }
            if !spec.files.is_empty() {
                let files: Vec<_> = spec.files.iter().map(String::as_str).collect();
                validate_files(&files)?;
                let ws = Workspace::new(
                    assignment_root
                        .ok_or("Enroll the project before claiming files.")?
                        .into(),
                );
                validate_workspace_files(&ws, &files)?;
                let local = crate::tools::ToolContext {
                    root: ws.root.clone(),
                    workspace: Arc::new(ws),
                    card_id: parent.id.clone(),
                    owner: "worker".into(),
                    board: None,
                    journal: None,
                    services: controller.tool_services(
                        &crate::run_context::RunContext::permission_probe(
                            controller.platform,
                            &parent.project_id,
                        ),
                    )?,
                };
                for path in &spec.files {
                    if allowlists
                        .iter()
                        .any(|list| !list.iter().any(|tool| tool == "attributed_edit"))
                        || ceilings.iter().any(|policy| {
                            !crate::tool_permissions::ToolCheck::evaluate(
                                policy,
                                "attributed_edit",
                                &serde_json::json!({"path": path}),
                                &local,
                            )
                            .is_ok_and(|check| !check.denied)
                        })
                    {
                        return Err(format!("File claim exceeds the parent's authority: {path}"));
                    }
                }
            }
            let owner_policy = controller.permissions.get(&spec.owner)?;
            let tools: Vec<_> = CHILD_TOOLS
                .iter()
                .filter(|&&tool| {
                    allowlists
                        .iter()
                        .all(|list| list.iter().any(|entry| entry == tool))
                        && (owner.tool_allow.is_empty()
                            || owner.tool_allow.iter().any(|entry| entry == tool))
                        && ceilings
                            .iter()
                            .chain(std::iter::once(&owner_policy))
                            .all(|p| p.advertises(&parent.project_id, tool))
                })
                .map(|tool| (*tool).to_owned())
                .collect();
            if spec
                .tool_allow
                .as_ref()
                .is_some_and(|wanted| wanted.iter().any(|tool| !tools.contains(tool)))
            {
                return Err("Requested tools exceed the inherited authority.".into());
            }
            let budget = spec.budget.clone().unwrap_or_else(|| cap.clone());
            if !budget_within(&budget, &cap) {
                return Err("Requested budget exceeds the parent card's budget.".into());
            }
            let tools = spec.tool_allow.clone().unwrap_or(tools);
            assignments.push(AssignmentRecord {
                parent_id: parent_id.into(),
                spec,
                tools,
                ceilings: ceilings.clone(),
                budget,
            });
        }
        controller.agents.with_definition_bindings(|| {
            for child in &assignments {
                if controller
                    .agents
                    .resolve(&child.spec.owner, &parent.project_id)?
                    .is_none()
                {
                    return Err("A child owner is no longer registered in this project.".into());
                }
            }
            controller.effects.begin(&key, parent_id)?;
            controller
                .board
                .delegate_batch(&key, parent_id, assignments, root.is_some())
                .map_err(error)
        })?
    };
    // The authoritative card/link/claim batch is transactional and keyed. A
    // crash after it commits can only reconcile that batch, never create it twice.
    if existing.is_some() {
        controller.effects.reconcile(&key, &ids.join(","))?;
    } else {
        controller.effects.complete(&key, &ids.join(","))?;
    }
    let children = controller
        .board
        .assigned_children(parent_id)
        .map_err(error)?;
    let mut views = Vec::new();
    for child in children.iter().filter(|child| ids.contains(&child.card.id)) {
        controller
            .budgets
            .initialize_budget(&child.card.id, &child.assignment.budget)
            .map_err(error)?;
        views.push(child.view());
    }
    controller
        .sessions
        .sync_child_cards(parent_id)
        .map_err(error)?;
    Ok(views)
}

pub(crate) fn call(
    ctx: &crate::tools::ToolContext<'_>,
    run: &crate::tools::ToolRun<'_>,
    args: &serde_json::Value,
) -> Result<crate::tools::ToolResult, crate::tools::ToolError> {
    use crate::tools::{ToolError, ToolResult};
    if run.subagent {
        return Err(ToolError::EgressDenied(
            "Only the top-level agent may delegate cards.".into(),
        ));
    }
    let request: Request = serde_json::from_value(args.clone())
        .map_err(|err| ToolError::BadArguments(err.to_string()))?;
    let parent = run
        .interaction
        .card_id
        .or(request.parent_id.as_deref())
        .ok_or_else(|| ToolError::BadArguments("Choose a parent card in this project.".into()))?
        .to_owned();
    let project = ctx
        .services
        .project
        .as_deref()
        .ok_or_else(|| ToolError::BadArguments("No project selected.".into()))?;
    if run.interaction.card_id.is_some() && run.interaction.card_id != Some(ctx.card_id.as_str()) {
        return Err(ToolError::EgressDenied(
            "Only the parent run can split its card.".into(),
        ));
    }
    if run.interaction.card_id.is_some() && !ctx.workspace.deltas_for(&ctx.card_id).is_empty() {
        return Err(ToolError::Workspace(
            "Split the card before making attributed edits.".into(),
        ));
    }
    let rows = split(
        run.interaction.controller,
        &parent,
        Some(project),
        Some((run.agent, run.tool_allow)),
        run.interaction.card_id.map(|_| ctx.root.as_path()),
        request,
    )
    .map_err(ToolError::Workspace)?;
    if run.interaction.card_id.is_none() {
        let created = if run.interaction.session_id.is_none() {
            run.chat_session
                .map(|slot| {
                    run.interaction.controller.sessions.ensure_chat(
                        slot,
                        run.agent,
                        project,
                        run.chat_input,
                        run.chat_attachments,
                        crate::profiles::GENERAL,
                    )
                })
                .transpose()
                .map_err(|err| ToolError::Workspace(err.to_string()))?
        } else {
            None
        };
        if let Some(session) = run
            .interaction
            .session_id
            .or(created.as_ref().map(|session| session.id.as_str()))
        {
            run.interaction
                .controller
                .sessions
                .link_delegation_chat(&parent, session, &rows)
                .map_err(|err| ToolError::Workspace(err.to_string()))?;
        }
    }
    if let Some(observer) = run.observer {
        for row in &rows {
            observer(crate::chat_model::ChatEvent::ChildCard(transcript_entry(
                row,
            )));
        }
    }
    Ok(ToolResult {
        output: serde_json::json!({"parent_id":parent,"children":rows}).to_string(),
        log_handle: None,
        revision: None,
    })
}

pub(crate) fn transcript_entry(row: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "card_id": row["card_id"], "title": row["title"], "status": row["status"], "assignee": row["owner"],
    })
}

pub(crate) fn prepare_budget(
    controller: &Controller,
    id: &str,
    child: &AssignmentRecord,
) -> Result<Option<Duration>, String> {
    let cap = card_budget(controller, &child.parent_id)?;
    let budget = card_budget(controller, id)?;
    if !budget_within(&budget, &cap) || !budget_within(&budget, &child.budget) {
        return Err("The child budget exceeds its inherited ceiling.".into());
    }
    let retries = controller
        .board
        .attempts(id)
        .map_err(error)?
        .len()
        .saturating_sub(1);
    if budget.max_retries.is_some_and(|max| retries > max as usize) {
        return Err("The child card has no retry budget left.".into());
    }
    let usage = controller.budgets.usage(id).map_err(error)?;
    Ok(budget
        .max_duration_secs
        .map(|max| Duration::from_secs(max.saturating_sub(usage.elapsed_secs))))
}

#[derive(Debug)]
pub(crate) struct ChildTranscripts {
    pub board: Arc<Board>,
    pub usage: Arc<crate::usage::UsageLedger>,
}

impl ChildTranscripts {
    pub fn sync(
        &self,
        sessions: &crate::sessions::SessionRegistry,
        parent: &str,
    ) -> Result<(), String> {
        use serde_json::json;
        for (child, assignee, summary) in self.board.delegated_cards(parent).map_err(error)? {
            let run = sessions
                .card_sessions(&child.id)
                .map_err(error)?
                .into_iter()
                .next();
            let usage = if let Some(id) = &run {
                let usage = self.usage.summary_for_session(id)?;
                if usage.records == 0 {
                    None
                } else {
                    let mut data = json!({
                        "tokens": usage.input_tokens + usage.output_tokens + usage.cache_read_tokens + usage.cache_write_tokens,
                        "cost": usage.cost,
                    });
                    if usage.estimated {
                        data["estimated"] = json!(true);
                    }
                    Some(data)
                }
            } else {
                None
            };
            let result = match (&run, summary, child.status) {
                (_, Some(text), _) if !text.is_empty() => Some(text),
                (
                    Some(id),
                    _,
                    CardStatus::Review
                    | CardStatus::Done
                    | CardStatus::Canceled
                    | CardStatus::Blocked
                    | CardStatus::Archived,
                ) => sessions.last_assistant(id).map_err(error)?,
                _ => None,
            };
            let redacted = result.as_deref().map(crate::traces::TraceStore::redact);
            let entry = json!({
                "card_id": child.id, "title": child.title, "status": child.status, "assignee": assignee,
                "result_excerpt": redacted.as_deref().map(|text| crate::types::excerpt(text, 2048)),
                "usage": usage,
            });
            sessions
                .put_child_card(parent, &child, &entry.to_string())
                .map_err(error)?;
        }
        Ok(())
    }
}

/// A parent-owned, immutable contract revision. Chat does not change it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractRevision {
    pub version: u32,
    pub revision: Revision,
    pub text: String,
}

/// A request to delegate a bounded deliverable on the parent's project.
pub struct ChildSpec<'a> {
    pub title: &'a str,
    pub worker: &'a str,
    pub deliverable: &'a str,
    pub files: &'a [&'a str],
    pub dependencies: &'a [&'a str],
}

/// A delegated card's durable scope and original accepted contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Child {
    pub card_id: String,
    pub parent_id: String,
    pub worker: String,
    pub deliverable: String,
    pub files: Vec<String>,
    pub budget: Budget,
    pub contract: ContractRevision,
}

#[derive(Serialize, Deserialize)]
struct Assignment {
    parent_id: String,
    worker: String,
    deliverable: String,
    files: Vec<String>,
    budget: Budget,
    contract_version: u32,
}

/// Trusted controller service for a board, its budget ledger, and workspace.
pub struct Delegation<'a> {
    conn: Connection,
    board: &'a Board,
    budgets: &'a BudgetLedger,
    ws: &'a Workspace,
}

impl<'a> Delegation<'a> {
    /// Open or restore delegation metadata in its own database file.
    pub fn open(
        path: &Path,
        board: &'a Board,
        budgets: &'a BudgetLedger,
        ws: &'a Workspace,
    ) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(error)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(error)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS m4_parents (
                id TEXT PRIMARY KEY, owner TEXT NOT NULL, files TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS m4_contracts (
                parent TEXT NOT NULL, version INTEGER NOT NULL, text TEXT NOT NULL,
                PRIMARY KEY(parent, version)
             );
             CREATE TABLE IF NOT EXISTS m4_active_children (id TEXT PRIMARY KEY);",
        )
        .map_err(error)?;
        Ok(Self {
            conn,
            board,
            budgets,
            ws,
        })
    }

    /// Record the operator's choice of integration owner and allowed file scope.
    pub fn name_owner(&self, parent: &str, owner: &str, files: &[&str]) -> Result<(), String> {
        let card = self.board.card(parent).map_err(error)?;
        if is_delegated(&card) || owner.trim().is_empty() {
            return Err("a feature requires a non-child card and a named owner".into());
        }
        validate_files(files)?;
        self.validate_workspace_files(files)?;
        let files = serde_json::to_string(files).map_err(error)?;
        self.conn
            .execute(
                "INSERT INTO m4_parents VALUES (?1, ?2, ?3)",
                params![parent, owner, files],
            )
            .map_err(error)?;
        Ok(())
    }

    /// Accept a contract as the integration owner, if the known version is current.
    /// Supply no expected version only for the first revision.
    pub fn accept_contract(
        &self,
        parent: &str,
        actor: &str,
        expected: Option<u32>,
        text: &str,
    ) -> Result<ContractRevision, String> {
        let tx = self.transaction()?;
        self.require_owner(&tx, parent, actor)?;
        let current: Option<u32> = tx
            .query_row(
                "SELECT MAX(version) FROM m4_contracts WHERE parent = ?1",
                [parent],
                |row| row.get(0),
            )
            .map_err(error)?;
        if current != expected || text.trim().is_empty() {
            return Err("contract text is empty or expected version is stale".into());
        }
        let version = current
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("contract version exhausted")?;
        tx.execute(
            "INSERT INTO m4_contracts VALUES (?1, ?2, ?3)",
            params![parent, version, text],
        )
        .map_err(error)?;
        tx.commit().map_err(error)?;
        Ok(contract(version, text.into()))
    }

    /// Return the current accepted contract, not any proposal in the channel.
    pub fn contract(&self, parent: &str) -> Result<ContractRevision, String> {
        current_contract(&self.conn, parent)
    }

    /// Return a previous accepted revision.
    pub fn contract_revision(
        &self,
        parent: &str,
        version: u32,
    ) -> Result<ContractRevision, String> {
        let text = self
            .conn
            .query_row(
                "SELECT text FROM m4_contracts WHERE parent = ?1 AND version = ?2",
                params![parent, version],
                |row| row.get(0),
            )
            .map_err(error)?;
        Ok(contract(version, text))
    }

    /// Create a linked Draft card, reserve its files, and inherit the parent's
    /// per-card limits. The authenticated actor must be the integration owner.
    pub fn delegate(
        &self,
        parent: &str,
        actor: &str,
        spec: ChildSpec<'_>,
    ) -> Result<Child, String> {
        let tx = self.transaction()?;
        let allowed = self.require_owner(&tx, parent, actor)?;
        validate_files(spec.files)?;
        if spec.title.trim().is_empty()
            || spec.worker.trim().is_empty()
            || spec.deliverable.trim().is_empty()
        {
            return Err("delegation requires a title, worker, and deliverable".into());
        }
        if spec
            .files
            .iter()
            .any(|file| !allowed.iter().any(|path| path == file))
        {
            return Err("delegation exceeds the parent's file scope".into());
        }
        self.validate_workspace_files(spec.files)?;
        let parent_card = self.board.card(parent).map_err(error)?;
        for dep in spec.dependencies {
            if *dep == parent
                || self.board.card(dep).map_err(error)?.project_id != parent_card.project_id
            {
                return Err(format!(
                    "dependency must be another card in this project: {dep}"
                ));
            }
        }
        let accepted = current_contract(&tx, parent)?;
        let budget = self.budgets.budget(parent).map_err(error)?;
        let assignment = Assignment {
            parent_id: parent.into(),
            worker: spec.worker.into(),
            deliverable: spec.deliverable.into(),
            files: spec.files.iter().map(|path| (*path).into()).collect(),
            budget: budget.clone(),
            contract_version: accepted.version,
        };
        let body = format!(
            "{CHILD_MARKER}{}",
            serde_json::to_string(&assignment).map_err(error)?
        );
        let mut claims: Vec<FileClaim> = Vec::new();
        let result: Result<Child, String> = (|| {
            for path in spec.files {
                claims.push(self.ws.claim(path, spec.worker).map_err(error)?);
            }
            let card = self
                .board
                .create_card(
                    &parent_card.project_id,
                    spec.title,
                    &body,
                    parent_card.priority,
                    spec.dependencies,
                )
                .map_err(error)?;
            self.budgets.set_budget(&card.id, &budget).map_err(error)?;
            tx.execute("INSERT INTO m4_active_children VALUES (?1)", [&card.id])
                .map_err(error)?;
            self.board
                .register_delegated_child(parent, &card.id, spec.worker)
                .map_err(error)?;
            tx.commit().map_err(error)?;
            Ok(assignment.into_child(card.id, accepted))
        })();
        let mut result = result;
        if let Err(root_err) = &mut result {
            let mut failed = Vec::new();
            for claim in claims {
                if let Err(release_err) = self.ws.release(&claim.path, claim.generation) {
                    failed.push(format!("{}: {release_err}", claim.path));
                }
            }
            if !failed.is_empty() {
                root_err.push_str(&format!(
                    " (failed to release claim(s): {})",
                    failed.join(", ")
                ));
            }
        }
        result
    }

    /// List linked children. A partially provisioned child blocks integration
    /// instead of being silently omitted.
    pub fn children(&self, parent: &str) -> Result<Vec<Child>, String> {
        let card = self.board.card(parent).map_err(error)?;
        let mut children = Vec::new();
        for card in self.board.cards(&card.project_id).map_err(error)? {
            let Some(payload) = card.body.strip_prefix(CHILD_MARKER) else {
                continue;
            };
            let assignment: Assignment = serde_json::from_str(payload).map_err(error)?;
            if assignment.parent_id != parent {
                continue;
            }
            self.require_active(&card.id)?;
            let accepted = self.contract_revision(parent, assignment.contract_version)?;
            children.push(assignment.into_child(card.id, accepted));
        }
        children.sort_by(|a, b| a.card_id.cmp(&b.card_id));
        Ok(children)
    }

    /// Apply an attributed edit only inside this active child's assignment.
    pub fn edit_child(
        &self,
        card: &str,
        actor: &str,
        path: &str,
        after: &str,
    ) -> Result<Delta, String> {
        let card = self.board.card(card).map_err(error)?;
        self.require_active(&card.id)?;
        let assignment: Assignment = serde_json::from_str(
            card.body
                .strip_prefix(CHILD_MARKER)
                .ok_or("card has no assignment")?,
        )
        .map_err(error)?;
        if assignment.worker != actor || !assignment.files.iter().any(|file| file == path) {
            return Err("edit exceeds the child's assignment".into());
        }
        if !matches!(card.status, CardStatus::Running | CardStatus::Review) {
            return Err("child must be running or in review".into());
        }
        self.validate_workspace_files(&[path])?;
        self.ws.edit(&card.id, path, actor, after).map_err(error)
    }

    /// Check the card's role before a publisher handles its evidence.
    /// Delegated cards can never target the forge; parent cards require their
    /// named integration owner. Other publication policy still applies.
    pub fn authorize_target(&self, card: &str, actor: &str) -> Result<(), String> {
        if is_delegated(&self.board.card(card).map_err(error)?) {
            return Err(format!(
                "delegated card {card} cannot publish to the target"
            ));
        }
        if self.owner(card)?.is_some_and(|owner| owner != actor) {
            return Err(format!("{actor} is not the integration owner of {card}"));
        }
        Ok(())
    }

    /// Return the named owner of a feature, or none for an ordinary card.
    pub fn owner(&self, card: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row(
                "SELECT owner FROM m4_parents WHERE id = ?1",
                [card],
                |row| row.get(0),
            )
            .optional()
            .map_err(error)
    }

    pub(crate) fn board(&self) -> &Board {
        self.board
    }

    pub(crate) fn workspace(&self) -> &Workspace {
        self.ws
    }

    fn transaction(&self) -> Result<Transaction<'_>, String> {
        Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).map_err(error)
    }

    fn require_active(&self, card: &str) -> Result<(), String> {
        let active: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM m4_active_children WHERE id = ?1)",
                [card],
                |row| row.get(0),
            )
            .map_err(error)?;
        if !active {
            return Err(format!("child {card} was not provisioned"));
        }
        Ok(())
    }

    fn validate_workspace_files(&self, files: &[&str]) -> Result<(), String> {
        validate_workspace_files(self.ws, files)
    }

    fn require_owner(
        &self,
        conn: &Connection,
        parent: &str,
        actor: &str,
    ) -> Result<Vec<String>, String> {
        let (owner, files): (String, String) = conn
            .query_row(
                "SELECT owner, files FROM m4_parents WHERE id = ?1",
                [parent],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(error)?;
        if owner != actor {
            return Err(format!("{actor} is not the integration owner of {parent}"));
        }
        serde_json::from_str(&files).map_err(error)
    }
}

impl Assignment {
    fn into_child(self, card_id: String, contract: ContractRevision) -> Child {
        Child {
            card_id,
            parent_id: self.parent_id,
            worker: self.worker,
            deliverable: self.deliverable,
            files: self.files,
            budget: self.budget,
            contract,
        }
    }
}

fn current_contract(conn: &Connection, parent: &str) -> Result<ContractRevision, String> {
    conn.query_row(
        "SELECT version, text FROM m4_contracts WHERE parent = ?1 ORDER BY version DESC LIMIT 1",
        [parent],
        |row| Ok(contract(row.get(0)?, row.get(1)?)),
    )
    .map_err(error)
}

fn contract(version: u32, text: String) -> ContractRevision {
    ContractRevision {
        version,
        revision: revision_of(text.as_bytes()),
        text,
    }
}

fn validate_workspace_files(ws: &Workspace, files: &[&str]) -> Result<(), String> {
    let root = ws.root.canonicalize().map_err(error)?;
    for path in files {
        let full = root.join(path);
        if full.canonicalize().map_err(error)? != full || !full.is_file() {
            return Err(format!("not a regular workspace path: {path}"));
        }
    }
    Ok(())
}

fn validate_files(files: &[&str]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    if files.is_empty() {
        return Err("file scope is required".into());
    }
    for &file in files {
        let canonical = Path::new(file)
            .components()
            .map(|part| match part {
                Component::Normal(name) if name != ".git" => name.to_str(),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(|parts| parts.join("/"));
        if file.is_empty()
            || file.contains(['\\', '\0'])
            || canonical.as_deref() != Some(file)
            || !seen.insert(file)
        {
            return Err(format!("expected a unique relative file path: {file}"));
        }
    }
    Ok(())
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}
