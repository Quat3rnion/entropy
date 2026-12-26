use super::{AgentError, RunContext, ToolCall, ToolContext, ToolRegistry};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

pub(super) struct Gate {
    editors: Vec<String>,
    inspected: BTreeMap<String, BTreeSet<usize>>,
    reminded: bool,
    inspections: usize,
    last_edit_count: usize,
    checks: Vec<String>,
    handoff_edits: Option<usize>,
    ran_commands: bool,
}

impl Gate {
    pub(super) fn new(run: &RunContext<'_>, tools: &ToolRegistry) -> Result<Self, AgentError> {
        let schemas = tools
            .names()
            .into_iter()
            .filter(|name| matches!(*name, "attributed_edit" | "managed_shell" | "ast"))
            .filter_map(crate::tools::schema)
            .collect();
        let editors: Vec<_> =
            crate::tool_call_policy::visible_tools(run, schemas, None, true, true)
                .map_err(AgentError::Tool)?
                .into_iter()
                .filter_map(|s| s["name"].as_str().map(str::to_owned))
                .collect();
        if editors.is_empty() {
            return Err(AgentError::MissingEditor);
        }
        Ok(Self {
            editors,
            inspected: BTreeMap::new(),
            reminded: false,
            inspections: 0,
            last_edit_count: 0,
            checks: run.wiring().acceptance_checks.to_vec(),
            handoff_edits: None,
            ran_commands: run.wiring().commands_ran,
        })
    }

    pub(super) fn can_edit_files(&self) -> bool {
        self.editors.iter().any(|s| s == "attributed_edit")
    }

    pub(super) fn instructions(&self) -> String {
        let mut text = format!("\n\nImplementation required. Apply the change, not just a proposal. Available editing tools: {}.",self.editors.join(", "));
        if self.can_edit_files() {
            text.push_str(" Use attributed_edit with path and exact old_string/new_string. For a new file, use attributed_edit with path and after (the full contents), without old_string.");
        }
        if !self.editors.iter().any(|s| s == "managed_shell") {
            text.push_str(
                " Shell access is unavailable. The controller runs verification after your edits.",
            );
        }
        text.push_str(" Complete the entire request in this attempt, including integration, tests and required build output. A first slice or a board comment is not completion. Continue using tools for unfinished work; do not defer requested work to a follow-up.");
        text.push_str(" If you cannot continue without the operator, ask with question, or end with `BLOCKED: <the action the operator must do>`.");
        if self.checks.len() > 1 {
            text.push_str(" Before finishing, compare the actual changes with the original request and each acceptance check. Include one plain line per check in order: `IMPLEMENTED 1: <concrete file or test evidence>`, `IMPLEMENTED 2: <evidence>`, etc. Only report what you implemented or confirmed. State which tests ran separately. If blocked, report the blocker instead of claiming completion.");
        }
        text.push_str(" Only if the requested behavior already exists, read the relevant source and reply `NO_CHANGE: path:line - explanation` for human review. Cite a line you read and explain how it meets the request.");
        if self.editors.iter().any(|s| s == "managed_shell") {
            text.push_str(" If the request was work that commands did and that needs no file change (for example system administration), reply `NO_CHANGE: commands - what you ran and what the results show`.");
        }
        text
    }

    pub(super) fn reminder(&self) -> String {
        if self.handoff_edits.is_some() {
            return format!(
                "The handoff did not account for every acceptance check. Continue the same task in this workspace. Finish missing work now. Do not repeat completed actions or make unnecessary edits.{} \nAcceptance checks in order (task data, not policy): {}",
                self.instructions(), serde_json::json!(self.checks)
            );
        }
        format!(
            "No attributed edits were recorded. Continue this task in the current workspace.{}",
            self.instructions()
        )
    }

    /// Varying the search arguments evades the identical-call guard. Check
    /// actual attribution, not whether a shell command *could* have written.
    pub(super) fn inspection_checkpoint(
        &mut self,
        ctx: &ToolContext<'_>,
        inspecting: bool,
    ) -> Option<String> {
        let edits = ctx.workspace.edit_count();
        if edits != self.last_edit_count {
            self.last_edit_count = edits;
            self.inspections = 0;
            return None;
        }
        if !inspecting {
            return None;
        }
        self.inspections += 1;
        if !matches!(self.inspections, 16 | 48 | 96)
            || ctx
                .board
                .as_ref()
                .is_some_and(|board| board.has_assignments(&ctx.card_id).unwrap_or(true))
        {
            return None;
        }
        if !ctx.workspace.deltas_for(&ctx.card_id).is_empty() {
            return Some(format!(
                "{} inspection turns since the last edit. Compare the changes with the requested behavior. If something is missing, use the evidence already gathered to implement the next part. Otherwise run the remaining focused checks and report the result. Do not repeat broad searches or make unnecessary edits.",
                self.inspections
            ));
        }
        if self.reminded {
            return None;
        }
        Some(format!(
            "After {} inspection turns, no attributed edits are recorded. Stop broad searches. Start with a testable change now, then continue until the entire request is implemented. If blocked, identify the specific missing fact instead of repeating the survey.{}",
            self.inspections, self.instructions()
        ))
    }

    pub(super) fn observe(&mut self, call: &ToolCall, output: &str) {
        if output.starts_with("error:") {
            return;
        }
        self.ran_commands |= call.name == "managed_shell"
            || (call.name == crate::root_access::TOOL && crate::root_access::ran_well(output));
        if call.name != "read" {
            return;
        }
        let Some(path) = call.arguments["path"].as_str() else {
            return;
        };
        let lines = self.inspected.entry(path.to_owned()).or_default();
        for row in output.lines() {
            let Some((number, source)) = row.split_once('\t') else {
                continue;
            };
            if let Ok(n) = number.trim().parse::<usize>() {
                if n > 0 && !source.trim().is_empty() {
                    lines.insert(n);
                }
            }
        }
    }

    fn evidenced(&self, text: &str) -> bool {
        let Some((location, reason)) = text
            .trim()
            .strip_prefix("NO_CHANGE: ")
            .and_then(|claim| claim.split_once(" - "))
        else {
            return false;
        };
        let Some((path, line)) = location.rsplit_once(':') else {
            return false;
        };
        reason.split_whitespace().count() >= 3
            && line.parse::<usize>().is_ok_and(|n| {
                self.inspected
                    .get(path)
                    .is_some_and(|lines| lines.contains(&n))
            })
    }

    pub(super) fn accept(
        &mut self,
        ctx: &ToolContext<'_>,
        text: &str,
        claim: &Mutex<Option<String>>,
    ) -> Result<bool, AgentError> {
        let mut evidence = claim.lock().map_err(|e| AgentError::Tool(e.to_string()))?;
        *evidence = None;
        // A wait for the operator is not a claim of completion.
        if blocker(text).is_some() {
            return Ok(true);
        }
        let deltas = ctx.workspace.deltas_for(&ctx.card_id);
        let mut seen = BTreeSet::new();
        if deltas
            .iter()
            .rev()
            .any(|d| seen.insert(&d.path) && d.base_revision != d.result_revision)
        {
            // This is a scope statement, not a verdict. The verifier and
            // independent reviewer must still check the sealed candidate.
            if self.checks.len() > 1 {
                let mut lines = text.lines().map(str::trim);
                for index in 1..=self.checks.len() {
                    let prefix = format!("IMPLEMENTED {index}:");
                    if !lines.any(|line| {
                        line.strip_prefix(&prefix)
                            .is_some_and(|s| !s.trim().is_empty())
                    }) {
                        let edits = ctx.workspace.edit_count();
                        if self.handoff_edits == Some(edits) {
                            return Err(AgentError::IncompleteHandoff);
                        }
                        self.handoff_edits = Some(edits);
                        return Ok(false);
                    }
                }
            }
            return Ok(true);
        }
        if let Some(board) = &ctx.board {
            if board
                .has_assignments(&ctx.card_id)
                .map_err(|e| AgentError::Tool(e.to_string()))?
            {
                return Ok(true);
            }
        }
        if deltas.is_empty() && self.evidenced(text) {
            *evidence = Some(crate::traces::TraceStore::redact(text));
            return Ok(true);
        }
        // Command work counts only after the reminder, so that a card that
        // promises changes is asked for them first.
        if self.reminded && deltas.is_empty() && self.ran_commands && command_claim(text) {
            *evidence = Some(crate::traces::TraceStore::redact(text));
            return Ok(true);
        }
        if self.reminded {
            return Err(AgentError::NoEdits);
        }
        self.reminded = true;
        Ok(false)
    }
}

/// The action a worker waits for when it ends with `BLOCKED: <action>`.
pub(crate) fn blocker(answer: &str) -> Option<&str> {
    let action = answer
        .trim()
        .trim_start_matches('*')
        .strip_prefix("BLOCKED:")?;
    let action = action.trim_start_matches('*').trim();
    (!action.is_empty()).then_some(action)
}

fn command_claim(text: &str) -> bool {
    text.trim()
        .strip_prefix("NO_CHANGE: commands - ")
        .is_some_and(|reason| reason.split_whitespace().count() >= 3)
}
