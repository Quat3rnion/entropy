//! One wrong openui-lang block goes back to the agent before the turn ends.

use super::{AgentError, RunOptions};
use crate::chat_model::ChatEvent;
use crate::sessions::{Injection, InjectionKind, InjectionState, SessionRegistry};

/// Requests for one operator message.
const MAX_CORRECTIONS: usize = 2;

/// A reply that would end the turn, with what can forbid one more request.
pub(super) struct Reply<'a, 'run> {
    pub text: &'a str,
    pub options: &'a RunOptions<'run>,
    pub session: Option<(&'a SessionRegistry, &'a str)>,
    pub cancellation: Option<&'a crate::subagents::Cancellation>,
    pub spending: Option<&'a crate::spending::RunSpend<'a>>,
}

#[derive(Default)]
pub(super) struct Corrections {
    used: usize,
    /// The first reply that a correction was asked for, until a later reply
    /// arrives.
    open: Option<String>,
}

impl Corrections {
    /// A new operator message gets its own requests.
    pub(super) fn delivered(&mut self, injection: &Injection) {
        if injection.source.is_none() {
            self.used = 0;
        }
        self.open = None;
    }

    /// Executing a tool ends the pending openui correction context so a later
    /// unrelated failure cannot restore an earlier reply.
    pub(super) fn clear_open(&mut self) {
        self.open = None;
    }

    /// Records the reply and the request, and returns the request. A waiting
    /// message, a Stop and every limit of the run come first.
    pub(super) fn request(&mut self, reply: &Reply<'_, '_>) -> Result<Option<String>, AgentError> {
        let options = reply.options;
        let open = self.open.take();
        let Some((sessions, id)) = reply
            .session
            .filter(|_| options.correct_blocks.is_some() && self.used < MAX_CORRECTIONS)
        else {
            return Ok(None);
        };
        let Some(note) = crate::openui::correction(reply.text) else {
            return Ok(None);
        };
        let idle = reply
            .cancellation
            .is_none_or(|token| !token.stopped() && !token.steering())
            && sessions.injections(id).is_ok_and(|items| {
                items
                    .iter()
                    .all(|item| item.state != InjectionState::Pending)
            });
        let in_time = !options.deadline.is_some_and(|deadline| deadline.reached());
        let in_budget =
            options.run_meter.as_ref().is_none_or(|meter| {
                meter.check_turns().is_ok()
                    && meter.budget.max_cost_usd.zip(reply.spending).is_none_or(
                        |(limit, spending)| {
                            crate::spending::check_run_cost(spending, limit).is_ok()
                        },
                    )
            }) && reply
                .spending
                .is_none_or(|spending| spending.allows_request());
        if !(idle && in_time && in_budget) {
            return Ok(None);
        }
        self.used += 1;
        self.open = Some(open.unwrap_or_else(|| reply.text.to_owned()));
        for (role, row) in [("assistant", reply.text), ("system", note.as_str())] {
            sessions
                .append(id, role, row)
                .map_err(|e| AgentError::Tool(e.to_string()))?;
        }
        if let Some(observer) = options.observer {
            // Stream consumers must not join two replies.
            observer(ChatEvent::Delta("\n\n".into()));
            observer(ChatEvent::Correction { text: note.clone() });
        }
        Ok(Some(note))
    }

    /// Whether the loop goes on to close the turn although a request failed:
    /// only a correction asked for that request. A Stop stays a Stop, which
    /// the loop then takes; otherwise the turn ends with the first reply.
    pub(super) fn failed(
        &mut self,
        options: &RunOptions<'_>,
        session: Option<(&SessionRegistry, &str)>,
        cancellation: Option<&crate::subagents::Cancellation>,
        error: &AgentError,
    ) -> Result<bool, AgentError> {
        let (Some(slot), Some((sessions, id))) = (options.correct_blocks, session) else {
            return Ok(false);
        };
        let Some(first) = self.open.take() else {
            return Ok(false);
        };
        let stop_waits = sessions.injections(id).is_ok_and(|items| {
            items.iter().any(|item| {
                item.kind == InjectionKind::Stop && item.state == InjectionState::Pending
            })
        });
        if stop_waits || cancellation.is_some_and(|token| token.stopped()) {
            return Ok(true);
        }
        let row = format!("{}{error}", crate::openui::FAILED_PREFIX);
        sessions
            .append(id, "system", &row)
            .map_err(|e| AgentError::Tool(e.to_string()))?;
        if let Some(observer) = options.observer {
            observer(ChatEvent::Correction { text: row });
        }
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(first);
        }
        Ok(true)
    }
}
