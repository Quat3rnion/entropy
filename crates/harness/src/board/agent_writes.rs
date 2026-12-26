//! Atomic board writes, their visible attribution, and their replay receipts.

use super::{best_of, board_io, publication, Board, BoardError, Card, CardStatus};
use crate::board_tools::{card_result, Command, Edit, WriteTool};
use crate::effect::effect_key;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

#[cfg(test)]
#[test]
fn similar_titles_keep_language_punctuation_and_versions_distinct() {
    let similar = |a, b| similar_title(&title_key(a), &title_key(b));
    assert!(!similar("Add C++ support", "Add C# support"));
    assert!(!similar("Update version 2.3", "Update version 2.4"));
    assert!(similar("Fix flaky test!", "Fix flaky tests"));
}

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
    let bare = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    let mut stmt = conn
        .prepare(
            "SELECT id, json_extract(payload, '$.title') FROM cards
         WHERE project_id = ?1 AND (substr(id, 1, length(?2)) = ?2
            OR (?3 AND substr(id, 1, length(?2) + 5) = 'card-' || lower(?2)))
         ORDER BY id",
        )
        .map_err(board_io)?;
    let rows = |row: &rusqlite::Row<'_>| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
    let matches: Vec<_> = stmt
        .query_map(params![project, id, bare], rows)
        .map_err(board_io)?
        .collect::<rusqlite::Result<_>>()
        .map_err(board_io)?;
    if let Some((id, _)) = matches
        .iter()
        .find(|(candidate, _)| candidate == id)
        .or_else(|| (matches.len() == 1).then(|| &matches[0]))
    {
        return Board::card_in(conn, id);
    }
    if !matches.is_empty() {
        let choices = matches
            .iter()
            .map(|(id, title)| format!("{id} {title}"))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(BoardError::Io(format!(
            "Card prefix {id:?} is ambiguous in this project:\n{choices}"
        )));
    }
    let mut recent = conn
        .prepare(
            "SELECT id, json_extract(payload, '$.title') FROM cards
         WHERE project_id = ?1 ORDER BY created_at DESC, id DESC LIMIT 5",
        )
        .map_err(board_io)?;
    let choices = recent
        .query_map([project], rows)
        .map_err(board_io)?
        .map(|row| {
            row.map(|(id, title)| format!("{} {title}", id.chars().take(13).collect::<String>()))
        })
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(board_io)?;
    let recent = if choices.is_empty() {
        "No cards in this project.".into()
    } else {
        format!("Recent cards:\n{}", choices.join("\n"))
    };
    Err(BoardError::Io(format!(
        "Card {id:?} not found in this project. Cards in another project are not accessible. {recent}"
    )))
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

fn result(conn: &Connection, card: &Card) -> Value {
    let mut result = card_result(card, require_idle(conn, card).is_ok());
    if early_phase(card.status) && Board::require_early_close_allowed(conn, card).is_err() {
        if let Some(moves) = result["allowed_moves"].as_array_mut() {
            moves.retain(|status| status != "canceled" && status != "archived");
        }
    }
    result
}

fn early_phase(status: CardStatus) -> bool {
    matches!(
        status,
        CardStatus::Draft | CardStatus::Triage | CardStatus::Todo
    )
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
                || call_id.strip_prefix("call-").is_some_and(|i| {
                    i.parse::<u64>().is_ok()
                        || i.strip_prefix('u')
                            .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
                }),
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

fn check_move(
    conn: &Connection,
    card: &Card,
    to: CardStatus,
    tool: WriteTool,
) -> Result<(), BoardError> {
    if early_phase(card.status) && matches!(to, CardStatus::Canceled | CardStatus::Archived) {
        Board::require_early_close_allowed(conn, card)
            .map_err(|err| move_error(conn, card, to, &err.to_string()))?;
    }
    let reason = match to {
        CardStatus::Ready if tool != WriteTool::Ready => "For ready, use board_ready_card.",
        CardStatus::Archived if tool != WriteTool::Archive => {
            "For archived, use board_archive_card."
        }
        CardStatus::Running => "Only the dispatcher can start a running attempt.",
        CardStatus::Done => "Only the operator can complete a card; use Complete in Workflow.",
        _ if !card.status.move_targets().contains(&to) => "Choose a move from allowed_moves.",
        CardStatus::Ready if Board::has_open_parent(conn, &card.id)? => {
            "This card cannot move to ready until its dependencies close."
        }
        _ => return Ok(()),
    };
    Err(move_error(conn, card, to, reason))
}

fn move_error(conn: &Connection, card: &Card, to: CardStatus, reason: &str) -> BoardError {
    BoardError::Io(format!(
        "Cannot move {} to {}: {reason} allowed_moves: {}. Use board_ready_card for ready, board_archive_card for archived, and board_move_card for other allowed moves.",
        card.id, to.as_str(), result(conn, card)["allowed_moves"],
    ))
}

fn title_key(title: &str) -> Vec<char> {
    title
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '+' | '#' | '.'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn similar_title(a: &[char], b: &[char]) -> bool {
    if a == b {
        return !a.is_empty();
    }
    let significant = |c: &&char| c.is_numeric() || matches!(c, '+' | '#' | '.');
    if a.iter()
        .filter(significant)
        .ne(b.iter().filter(significant))
    {
        return false;
    }
    let length = a.len().max(b.len());
    let limit = match length {
        10..=19 => 1,
        20.. => 2,
        _ => return false,
    };
    if a.len().abs_diff(b.len()) > limit {
        return false;
    }
    let mut row: Vec<_> = (0..=b.len()).collect();
    for (i, ac) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, bc) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(ac != bc)).min(1 + above.min(row[j]));
            diagonal = above;
        }
        if row.iter().all(|&n| n > limit) {
            return false;
        }
    }
    row[b.len()] <= limit
}

fn check_duplicate(conn: &Connection, project: &str, title: &str) -> Result<(), BoardError> {
    let key = title_key(title);
    let mut stmt = conn
        .prepare(
            "SELECT id, json_extract(payload, '$.title') FROM cards
         WHERE project_id = ?1 AND status NOT IN ('done', 'canceled', 'archived')
         ORDER BY created_at DESC, id",
        )
        .map_err(board_io)?;
    let rows = stmt
        .query_map([project], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(board_io)?;
    let mut matches = Vec::new();
    for row in rows {
        let (id, existing) = row.map_err(board_io)?;
        if title.trim().eq_ignore_ascii_case(existing.trim())
            || similar_title(&key, &title_key(&existing))
        {
            matches.push(format!("{id} {existing}"));
            if matches.len() == 5 {
                break;
            }
        }
    }
    if !matches.is_empty() {
        return Err(BoardError::Io(format!(
            "No card created: open cards in this project have matching or similar titles:\n{}\nCheck these with board_inspect. Retry with allow_duplicate: true only if this is distinct work.", matches.join("\n")
        )));
    }
    Ok(())
}

fn create(
    conn: &Connection,
    actor: &Actor<'_>,
    edit: Edit,
    parent: Option<String>,
    allow_duplicate: bool,
) -> Result<Card, BoardError> {
    let parent = parent
        .as_deref()
        .map(|id| scoped(conn, actor.project, id))
        .transpose()?;
    let title = edit.title.as_deref().unwrap_or_default().trim();
    if !allow_duplicate {
        check_duplicate(conn, actor.project, title)?;
    }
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
        let fields = fields(&conn, &card.id)?;
        let mut result = result(&conn, &card);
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
    ) -> Result<(bool, Option<String>), BoardError> {
        let conn = self.lock()?;
        if !actor.session.is_empty()
            && Receipt::new(actor, tool, call_id, args)
                .find(&conn)?
                .is_some()
        {
            return Ok((false, None));
        }
        let [target, reference] = command.cards();
        let mut canonical = None;
        // A create may name a parent, but the new child is the only card
        // it changes. Other operations require an idle target, except a
        // comment: it only appends history, so run state never gates it.
        if let Some(id) = target {
            let card = scoped(&conn, actor.project, id)?;
            if !matches!(command, Command::Create { .. }) {
                if let Command::Move { to, tool, .. } = command {
                    if let Err(err) = require_idle(&conn, &card) {
                        return Err(move_error(&conn, &card, *to, &err.to_string()));
                    }
                    check_move(&conn, &card, *to, *tool)?;
                } else if !matches!(command, Command::Comment { .. }) {
                    require_idle(&conn, &card)?;
                }
                canonical = Some(card.id);
            }
        }
        if let Some(id) = reference {
            scoped(&conn, actor.project, id)?;
        }
        if let Command::Create {
            edit,
            allow_duplicate: false,
            ..
        } = command
        {
            check_duplicate(
                &conn,
                actor.project,
                edit.title.as_deref().unwrap_or_default(),
            )?;
        }
        Ok((true, canonical))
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
            Command::Create {
                edit,
                parent,
                allow_duplicate,
            } => create(&tx, actor, edit, parent, allow_duplicate)?,
            Command::Update { card: id, edit } => update(&tx, actor, card(&id)?, edit)?,
            Command::Comment { card: id, text } => {
                // A history comment never depends on run state: resolve the
                // card project-scoped, without the idle gate a mutation needs.
                let card = scoped(&tx, actor.project, &id)?;
                Self::event(&tx, &card.id, "card.commented", &actor.detail(&text))?;
                card
            }
            Command::Move { card: id, to, tool } => {
                let mut card = scoped(&tx, actor.project, &id)?;
                if let Err(err) = require_idle(&tx, &card) {
                    return Err(move_error(&tx, &card, to, &err.to_string()));
                }
                check_move(&tx, &card, to, tool)?;
                let kind = match to {
                    CardStatus::Archived => "card.archived",
                    CardStatus::Ready => "card.ready",
                    _ => "card.moved",
                };
                Self::transition_in(&tx, &mut card, to, kind, false, Some(actor))
                    .map_err(|err| move_error(&tx, &card, to, &err.to_string()))?;
                card
            }
            Command::Link {
                card: id,
                dependency,
                remove,
            } => {
                let mut child = card(&id)?;
                let parent = scoped(&tx, actor.project, &dependency)?;
                let dependency = &parent.id;
                if child.dependencies.contains(dependency) != remove {
                    let current = if remove {
                        "not linked"
                    } else {
                        "already linked"
                    };
                    Self::event(
                        &tx,
                        &child.id,
                        "dependency.unchanged",
                        &actor.detail(&format!("Dependency {dependency} is {current}")),
                    )?;
                } else if remove {
                    Self::unlink_in(&tx, dependency, &mut child, Some(actor))?;
                } else {
                    Self::link_child_in(&tx, &parent, &mut child, false, Some(actor))?;
                }
                child
            }
        };
        let output = result(&tx, &outcome).to_string();
        tx.execute(
            "INSERT INTO agent_board_effects VALUES (?1,?2,?3,?4)",
            params![receipt.key, receipt.call_key, receipt.args_key, output],
        )
        .map_err(board_io)?;
        tx.commit().map_err(board_io)?;
        Ok(output)
    }
}

#[cfg(test)]
#[test]
fn agent_write_records_a_comment_on_a_running_card() {
    // Direct assertion on the agent_write gate: a history comment must be
    // recorded even while the card has a running attempt. This bypasses the
    // policy pre-check (agent_write_will_mutate) and covers the second gate.
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("Demo").unwrap();
    let card = board
        .create_card(&project.id, "Running note target", "", 0, &[])
        .unwrap();
    board.ready(&card.id).unwrap();
    board.mark_running(&card.id).unwrap();
    let actor = Actor {
        project: &project.id,
        agent: "worker",
        session: "session-1",
        proposal: false,
    };
    let text = "Progress while running.";
    let output = board
        .agent_write(
            &actor,
            Command::Comment {
                card: card.id.clone(),
                text: text.to_string(),
            },
            "board_comment",
            "call-1",
            &json!({"card_id": card.id.clone(), "text": text.to_string()}),
        )
        .expect("a comment on a running card must be accepted at the agent_write layer");
    assert!(output.contains(card.id.as_str()), "{output}");
    let events = board.events(&card.id).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.kind == "card.commented" && e.detail.contains(text)),
        "{events:?}"
    );
}
