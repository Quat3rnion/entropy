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

/// Identify a delegated card without opening delegation metadata.
/// The caller must supply a card loaded from the trusted board.
pub fn is_delegated(card: &Card) -> bool {
    card.body.starts_with(CHILD_MARKER)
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
            tx.commit().map_err(error)?;
            Ok(assignment.into_child(card.id, accepted))
        })();
        if result.is_err() {
            for claim in claims {
                self.ws
                    .release(&claim.path, claim.generation)
                    .map_err(error)?;
            }
        }
        let child = result?;
        self.board
            .register_delegated_child(parent, &child.card_id, spec.worker)
            .map_err(error)?;
        Ok(child)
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
        let root = self.ws.root.canonicalize().map_err(error)?;
        for path in files {
            let full = root.join(path);
            if full.canonicalize().map_err(error)? != full || !full.is_file() {
                return Err(format!("not a regular workspace path: {path}"));
            }
        }
        Ok(())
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
        if file.is_empty() || canonical.as_deref() != Some(file) || !seen.insert(file) {
            return Err(format!("expected a unique relative file path: {file}"));
        }
    }
    Ok(())
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}
