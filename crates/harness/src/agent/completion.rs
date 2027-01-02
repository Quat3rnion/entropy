use super::{AgentError, RunContext, ToolCall, ToolContext, ToolRegistry};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

enum Rejection {
    NoEdits,
    IncompleteHandoff,
}

pub(super) struct Gate {
    editors: Vec<String>,
    inspected: BTreeMap<String, BTreeSet<usize>>,
    reminded: bool,
    inspections: usize,
    last_edit_count: usize,
    checks: Vec<String>,
    handoff_edits: Option<usize>,
    last_rejection: Option<Rejection>,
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
            last_rejection: None,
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
        if matches!(self.last_rejection, Some(Rejection::IncompleteHandoff)) {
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
        if call.name == "read" {
            let Some(path) = call.arguments["path"].as_str() else {
                return;
            };
            let lines = self
                .inspected
                .entry(normalize_path(path).to_owned())
                .or_default();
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
            return;
        }
        if call.name == "grep" {
            for row in output.lines() {
                let trimmed = row.trim();
                if trimmed.is_empty() || trimmed.starts_with('[') {
                    continue;
                }
                let Some((path, rest)) = trimmed.split_once(':') else {
                    continue;
                };
                let Some((number, source)) = rest.split_once(':') else {
                    continue;
                };
                if let Ok(n) = number.trim().parse::<usize>() {
                    if n > 0 && !source.trim().is_empty() {
                        self.inspected
                            .entry(normalize_path(path).to_owned())
                            .or_default()
                            .insert(n);
                    }
                }
            }
        }
    }

    fn evidenced(&self, text: &str) -> bool {
        text.lines().any(|raw_line| {
            let line = strip_markdown_prefix(raw_line);
            let Some((location, reason)) = line
                .strip_prefix("NO_CHANGE")
                .map(|rest| rest.trim_start_matches(['*', '`', ' ']))
                .and_then(|rest| rest.strip_prefix(':'))
                .map(|rest| rest.trim_start_matches(['*', '`', ' ']))
                .and_then(|claim| claim.split_once(" - "))
            else {
                return false;
            };
            let Some((path, line_spec)) = location.trim().rsplit_once(':') else {
                return false;
            };
            let path = normalize_path(path.trim().trim_matches(['*', '`']));
            let line_num = line_spec
                .trim()
                .trim_matches(['*', '`'])
                .split('-')
                .next()
                .and_then(|n| n.parse::<usize>().ok());
            reason.split_whitespace().count() >= 3
                && line_num.is_some_and(|n| {
                    self.inspected
                        .get(path)
                        .is_some_and(|lines| lines.contains(&n))
                })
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
        let has_net_changes = crate::attribution::has_net_changes(&deltas);
        if has_net_changes {
            // This is a scope statement, not a verdict. The verifier and
            // independent reviewer must still check the sealed candidate.
            if self.checks.len() > 1 {
                let normalized_lines: Vec<&str> = text.lines().map(strip_markdown_prefix).collect();
                for index in 1..=self.checks.len() {
                    let prefix = format!("IMPLEMENTED {index}");
                    let found = normalized_lines.iter().any(|line| {
                        line.strip_prefix(&prefix).is_some_and(|rest| {
                            let rest = rest.trim_start_matches(['*', '`', ' ']);
                            rest.strip_prefix(':').is_some_and(|evidence| {
                                !evidence.trim_matches(['*', '`', ' ']).is_empty()
                            })
                        })
                    });
                    if !found {
                        let edits = ctx.workspace.edit_count();
                        if self.handoff_edits == Some(edits) {
                            return Err(AgentError::IncompleteHandoff);
                        }
                        self.handoff_edits = Some(edits);
                        self.last_rejection = Some(Rejection::IncompleteHandoff);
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
        if !has_net_changes && self.evidenced(text) {
            *evidence = Some(crate::traces::TraceStore::redact(text));
            return Ok(true);
        }
        // Command work counts only after the reminder, so that a card that
        // promises changes is asked for them first.
        if self.reminded && !has_net_changes && self.ran_commands && command_claim(text) {
            *evidence = Some(crate::traces::TraceStore::redact(text));
            return Ok(true);
        }
        if self.reminded {
            return Err(AgentError::NoEdits);
        }
        self.reminded = true;
        self.last_rejection = Some(Rejection::NoEdits);
        Ok(false)
    }
}

fn normalize_path(path: &str) -> &str {
    let mut path = path.trim();
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    path
}

fn strip_markdown_prefix(line: &str) -> &str {
    let mut s = line.trim();
    loop {
        let prev = s;
        if let Some(rest) = s
            .strip_prefix("- ")
            .or_else(|| s.strip_prefix("* "))
            .or_else(|| s.strip_prefix("• "))
            .or_else(|| s.strip_prefix("> "))
        {
            s = rest.trim_start();
            continue;
        }
        // Strip leading markdown emphasis or code ticks around prefixes.
        if let Some(rest) = s.strip_prefix("**").or_else(|| s.strip_prefix("__")) {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix('*').or_else(|| s.strip_prefix('`')) {
            s = rest.trim_start();
            continue;
        }
        // Strip numbered list markers like `1. ` or `2) `.
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            let after_digits = &s[digits..];
            if let Some(rest) = after_digits
                .strip_prefix(". ")
                .or_else(|| after_digits.strip_prefix(") "))
            {
                s = rest.trim_start();
                continue;
            }
        }
        if s == prev {
            break;
        }
    }
    s
}

fn blocker_line(line: &str) -> Option<&str> {
    let s = strip_markdown_prefix(line);
    let rest = s.strip_prefix("BLOCKED")?;
    let rest = rest.trim_start_matches(['*', '`', ' ']);
    let action = rest
        .strip_prefix(':')?
        .trim_start_matches(['*', '`'])
        .trim();
    (!action.is_empty()).then_some(action)
}

/// The action a worker waits for when it ends with `BLOCKED: <action>`.
pub(crate) fn blocker(answer: &str) -> Option<&str> {
    if let Some(action) = blocker_line(answer) {
        return Some(action);
    }
    let last = answer.lines().rev().find(|line| !line.trim().is_empty())?;
    blocker_line(last)
}

fn command_claim(text: &str) -> bool {
    text.lines().any(|raw_line| {
        strip_markdown_prefix(raw_line)
            .strip_prefix("NO_CHANGE")
            .map(|rest| rest.trim_start_matches(['*', '`', ' ']))
            .and_then(|rest| rest.strip_prefix(':'))
            .map(|rest| rest.trim_start_matches(['*', '`', ' ']))
            .and_then(|rest| rest.strip_prefix("commands - "))
            .is_some_and(|reason| reason.split_whitespace().count() >= 3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::DisposableRepo;
    use crate::run_context::{RunContext, RunIdentity};
    use crate::run_wiring::RunWiring;
    use crate::tools::ToolServices;
    use std::sync::Arc;

    #[test]
    fn blocker_recognizes_leading_or_trailing_markdown_lines() {
        assert_eq!(blocker("BLOCKED: need API key"), Some("need API key"));
        assert_eq!(
            blocker("Checked the staging config and found missing creds.\n\n- **BLOCKED:** provide staging token"),
            Some("provide staging token")
        );
        assert_eq!(blocker("Everything completed cleanly."), None);
    }

    #[test]
    fn gate_accepts_markdown_implemented_lines_in_any_order_and_grep_no_change() {
        let repo = DisposableRepo::new("completion-gate-md");
        repo.write("app.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
        let ctx = ToolContext {
            root: repo.root.clone(),
            workspace: Arc::new(crate::workspace::Workspace::new(repo.root.clone())),
            card_id: "card-1".into(),
            owner: "worker".into(),
            services: ToolServices::default(),
            board: None,
            journal: None,
        };
        let checks = vec!["First check".to_string(), "Second check".to_string()];
        let identity = RunIdentity::of(&ctx, "worker", None);
        let run = RunContext::card(identity, None, false, &[], &[]).with_wiring(RunWiring {
            acceptance_checks: &checks,
            ..RunWiring::default()
        });
        let tools = ToolRegistry::builtins();
        let mut gate = Gate::new(&run, &tools).unwrap();

        // Observe a grep match and verify ./path:line NO_CHANGE claim succeeds.
        gate.observe(
            &ToolCall {
                id: "g1".into(),
                name: "grep".into(),
                arguments: serde_json::json!({"pattern": "add"}),
            },
            "[1 match in 1 file]\napp.rs:1:pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        );
        let claim = Mutex::new(None);
        assert!(gate
            .accept(
                &ctx,
                "- **NO_CHANGE:** `./app.rs:1-1` - The add function already sums a and b.",
                &claim,
            )
            .unwrap());
        assert!(claim.lock().unwrap().is_some());

        // Apply an edit and check markdown-formatted out-of-order IMPLEMENTED lines.
        ctx.workspace
            .edit(
                "card-1",
                "app.rs",
                "worker",
                "pub fn add(a: i32, b: i32) -> i32 { a + b + 0 }\n",
            )
            .unwrap();
        assert!(gate
            .accept(
                &ctx,
                "Summary of work:\n- **IMPLEMENTED 2:** verified second check in tests.\n- **IMPLEMENTED 1:** updated app.rs.\n",
                &claim,
            )
            .unwrap());
    }
}
