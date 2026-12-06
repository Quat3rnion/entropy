//! Atomic board writes, their visible attribution, and their replay receipts.

use super::{best_of, board_io, publication, Board, BoardError, Card, CardStatus};
use crate::board_tools::{card_result, Command, Edit};
use crate::effect::effect_key;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

pub(super) fn initialize(conn: &Connection) -> Result<(), BoardError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_board_effects (
             key TEXT PRIMARY KEY, call_key TEXT NOT NULL, args_key TEXT NOT NULL, output TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS agent_board_effects_call ON agent_board_effects(call_key);
         CREATE INDEX IF NOT EXISTS agent_board_effects_args ON agent_board_effects(args_key);
         CREATE TABLE IF NOT EXISTS agent_board_card_fields (
             card_id TEXT PRIMARY KEY, acceptance_checks TEXT NOT NULL, labels TEXT NOT NULL
         );",
    )
    .map_err(board_io)
}

pub(crate) struct Actor<'a> {
    pub project: &'a str,
    pub agent: &'a str,
    pub session: &'a str,
    pub proposal: bool,
}

impl Actor<'_> {
    pub(super) fn detail(&self, text: &str) -> String {
        let prefix = if self.proposal {
            "Proposal from agent"
        } else {
            "Agent"
        };
        crate::traces::TraceStore::redact(&format!(
            "{prefix} {} (session {}): {text}",
            self.agent, self.session
        ))
    }
}

#[derive(Default)]
pub(crate) struct Fields {
    pub acceptance_checks: Vec<String>,
    pub labels: Vec<String>,
}

pub(super) fn fields(conn: &Connection, id: &str) -> Result<Fields, BoardError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT acceptance_checks, labels FROM agent_board_card_fields WHERE card_id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(board_io)?;
    let Some((acceptance_checks, labels)) = row else {
        return Ok(Fields::default());
    };
    Ok(Fields {
        acceptance_checks: super::review::decode(&acceptance_checks)?,
        labels: super::review::decode(&labels)?,
    })
}

pub(super) fn save_fields(conn: &Connection, id: &str, fields: &Fields) -> Result<(), BoardError> {
    conn.execute(
        "INSERT INTO agent_board_card_fields VALUES (?1,?2,?3)
         ON CONFLICT(card_id) DO UPDATE SET acceptance_checks=excluded.acceptance_checks, labels=excluded.labels",
        params![id, json!(fields.acceptance_checks).to_string(), json!(fields.labels).to_string()],
    ).map_err(board_io)?;
    Ok(())
}

fn scoped(conn: &Connection, project: &str, id: &str) -> Result<Card, BoardError> {
    let card = Board::card_in(conn, id)?;
    if card.project_id != project {
        return Err(BoardError::Io(
            "This card belongs to another project.".into(),
        ));
    }
    Ok(card)
}

fn running(conn: &Connection, card: &Card) -> Result<bool, BoardError> {
    if card.status == CardStatus::Running {
        return Ok(true);
    }
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts
         WHERE card_id=?1 AND json_extract(payload, '$.finished_at') IS NULL)",
        [&card.id],
        |row| row.get(0),
    )
    .map_err(board_io)
}

pub(super) fn require_idle(conn: &Connection, card: &Card) -> Result<(), BoardError> {
    if running(conn, card)? {
        return Err(BoardError::Io(format!(
            "Card {} has a running attempt.",
            card.id
        )));
    }
    best_of::require_idle(conn, &card.id)?;
    publication::require_idle(conn, &card.id)?;
    Board::reject_queued_model(conn, &card.id)
}

fn result(conn: &Connection, card: &Card) -> Result<Value, BoardError> {
    Ok(card_result(
        card,
        !running(conn, card)? && !best_of::active(conn, &card.id)?,
    ))
}

struct Receipt {
    key: String,
    call_key: String,
    args_key: String,
    generated_id: bool,
}

impl Receipt {
    fn new(actor: &Actor<'_>, tool: &str, call_id: &str, args: &Value) -> Self {
        let scope = effect_key(&[
            "agent-board-v1",
            actor.project,
            actor.agent,
            actor.session,
            if actor.proposal { "proposal" } else { "write" },
        ]);
        let mut canonical = args.clone();
        canonical.sort_all_objects();
        let call_key = effect_key(&[&scope, call_id]);
        let args_key = effect_key(&[&scope, tool, &canonical.to_string()]);
        Self {
            key: effect_key(&[&call_key, &args_key]),
            call_key,
            args_key,
            generated_id: call_id.trim().is_empty()
                || call_id.starts_with("gemini-call-")
                || call_id
                    .strip_prefix("call-")
                    .is_some_and(|i| i.parse::<u64>().is_ok()),
        }
    }

    fn find(&self, conn: &Connection) -> Result<Option<String>, BoardError> {
        conn.query_row(
            "SELECT output FROM agent_board_effects WHERE key=?1 OR (
                args_key=?2 AND (?3 OR EXISTS(SELECT 1 FROM agent_board_effects WHERE call_key=?4))
             ) ORDER BY key=?1 DESC, rowid LIMIT 1",
            params![self.key, self.args_key, self.generated_id, self.call_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)
    }
}

fn check_move(conn: &Connection, card: &Card, to: CardStatus) -> Result<(), BoardError> {
    if !crate::board_tools::possible_move(to) || !card.status.move_targets().contains(&to) {
        return Err(BoardError::Io(format!(
            "Cannot move {} to {to:?}; allowed_moves: {}",
            card.id,
            result(conn, card)?["allowed_moves"],
        )));
    }
    if to == CardStatus::Ready && Board::has_open_parent(conn, &card.id)? {
        return Err(BoardError::Io(
            "This card cannot move to ready until its dependencies close.".into(),
        ));
    }
    Ok(())
}

fn create(
    conn: &Connection,
    actor: &Actor<'_>,
    edit: Edit,
    parent: Option<String>,
) -> Result<Card, BoardError> {
    let parent = parent
        .as_deref()
        .map(|id| scoped(conn, actor.project, id))
        .transpose()?;
    let title = edit.title.as_deref().unwrap_or_default().trim();
    let mut card = Board::insert_card_in(
        conn,
        None,
        None,
        actor.project,
        title,
        edit.goal.as_deref().unwrap_or_default(),
        edit.priority.unwrap_or_default(),
        &[],
        CardStatus::Draft,
        &actor.detail(&format!("Created {title}")),
    )?;
    let mut fields = Fields {
        acceptance_checks: edit.acceptance_checks.unwrap_or_default(),
        labels: edit.labels.unwrap_or_default(),
    };
    if actor.proposal {
        fields.labels.push("proposal".into());
    }
    if !fields.labels.is_empty() || !fields.acceptance_checks.is_empty() {
        save_fields(conn, &card.id, &fields)?;
    }
    if let Some(parent) = parent {
        // The edge changes the new child, not the parent or its attempt.
        Board::link_child_in(conn, &parent, &mut card, true, Some(actor))?;
    }
    Ok(card)
}

fn update(
    conn: &Connection,
    actor: &Actor<'_>,
    mut card: Card,
    edit: Edit,
) -> Result<Card, BoardError> {
    let mut changed = Vec::new();
    if let Some(title) = edit.title {
        card.title = title.trim().into();
        changed.push("title");
    }
    if let Some(goal) = edit.goal {
        if crate::delegation::is_delegated(&card) {
            return Err(BoardError::Io(
                "Cannot replace a delegated card's goal.".into(),
            ));
        }
        card.body = goal;
        changed.push("goal");
    }
    if let Some(priority) = edit.priority {
        card.priority = priority;
        changed.push("priority");
    }
    if edit.labels.is_some() || edit.acceptance_checks.is_some() {
        let mut fields = fields(conn, &card.id)?;
        if let Some(labels) = edit.labels {
            let proposal = fields.labels.iter().any(|label| label == "proposal");
            fields.labels = labels;
            if proposal {
                fields.labels.push("proposal".into());
            }
            changed.push("labels");
        }
        if let Some(checks) = edit.acceptance_checks {
            fields.acceptance_checks = checks;
            changed.push("acceptance checks");
        }
        save_fields(conn, &card.id, &fields)?;
    }
    Board::save(conn, &card)?;
    Board::event(
        conn,
        &card.id,
        "card.updated",
        &actor.detail(&format!("Updated {}", changed.join(", "))),
    )?;
    Ok(card)
}

impl Board {
    pub(crate) fn agent_card_fields(&self, id: &str) -> Result<Fields, BoardError> {
        fields(&*self.lock()?, id)
    }

    pub(crate) fn inspect_for_agent(&self, project: &str, id: &str) -> Result<Value, BoardError> {
        let conn = self.lock()?;
        let card = scoped(&conn, project, id)?;
        let fields = fields(&conn, id)?;
        let mut result = result(&conn, &card)?;
        result["title"] = json!(card.title);
        result["goal"] = json!(crate::delegation::card_description(&card));
        result["priority"] = json!(card.priority);
        result["dependencies"] = json!(card.dependencies);
        result["labels"] = json!(fields.labels);
        result["acceptance_checks"] = json!(fields.acceptance_checks);
        Ok(result)
    }

    /// Check target scope before asking the operator, and never ask about an
    /// invalid move. The transaction repeats these checks before any write.
    pub(crate) fn agent_write_will_mutate(
        &self,
        actor: &Actor<'_>,
        command: &Command,
        tool: &str,
        call_id: &str,
        args: &Value,
    ) -> Result<bool, BoardError> {
        let conn = self.lock()?;
        if !actor.session.is_empty()
            && Receipt::new(actor, tool, call_id, args)
                .find(&conn)?
                .is_some()
        {
            return Ok(false);
        }
        let [target, reference] = command.cards();
        // A create may name a parent, but the new child is the only card
        // it changes. Other operations require an idle target.
        if let Some(id) = target {
            let card = scoped(&conn, actor.project, id)?;
            if !matches!(command, Command::Create { .. }) {
                require_idle(&conn, &card)?;
                if let Command::Move { to, .. } = command {
                    check_move(&conn, &card, *to)?;
                }
            }
        }
        if let Some(id) = reference {
            scoped(&conn, actor.project, id)?;
        }
        Ok(true)
    }

    pub(crate) fn agent_write(
        &self,
        actor: &Actor<'_>,
        command: Command,
        tool: &str,
        call_id: &str,
        args: &Value,
    ) -> Result<String, BoardError> {
        if actor.proposal
            && !matches!(
                &command,
                Command::Create { parent: None, .. } | Command::Comment { .. }
            )
        {
            return Err(BoardError::Io(
                "plan mode: only unlinked proposal drafts and proposal comments".into(),
            ));
        }
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        // Store the result atomically with the mutation; there is no
        // unobservable state between the effect and its receipt.
        let receipt = Receipt::new(actor, tool, call_id, args);
        if let Some(output) = receipt.find(&tx)? {
            return Ok(output);
        }
        let card = |id| -> Result<Card, BoardError> {
            let card = scoped(&tx, actor.project, id)?;
            require_idle(&tx, &card)?;
            Ok(card)
        };
        let outcome = match command {
            Command::Create { edit, parent } => create(&tx, actor, edit, parent)?,
            Command::Update { card: id, edit } => update(&tx, actor, card(&id)?, edit)?,
            Command::Comment { card: id, text } => {
                let card = card(&id)?;
                Self::event(&tx, &id, "card.commented", &actor.detail(&text))?;
                card
            }
            Command::Move { card: id, to } => {
                let mut card = card(&id)?;
                check_move(&tx, &card, to)?;
                let kind = match to {
                    CardStatus::Archived => "card.archived",
                    CardStatus::Ready => "card.ready",
                    _ => "card.moved",
                };
                Self::transition_in(&tx, &mut card, to, kind, false, Some(actor))?;
                card
            }
            Command::Link {
                card: id,
                dependency,
                remove,
            } => {
                let mut child = card(&id)?;
                let parent = scoped(&tx, actor.project, &dependency)?;
                if child.dependencies.contains(&dependency) != remove {
                    let current = if remove {
                        "not linked"
                    } else {
                        "already linked"
                    };
                    Self::event(
                        &tx,
                        &id,
                        "dependency.unchanged",
                        &actor.detail(&format!("Dependency {dependency} is {current}")),
                    )?;
                } else if remove {
                    Self::unlink_in(&tx, &dependency, &mut child, Some(actor))?;
                } else {
                    Self::link_child_in(&tx, &parent, &mut child, false, Some(actor))?;
                }
                child
            }
        };
        let output = result(&tx, &outcome)?.to_string();
        tx.execute(
            "INSERT INTO agent_board_effects VALUES (?1,?2,?3,?4)",
            params![receipt.key, receipt.call_key, receipt.args_key, output],
        )
        .map_err(board_io)?;
        tx.commit().map_err(board_io)?;
        Ok(output)
    }
}
