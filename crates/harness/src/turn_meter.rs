//! Run-local feedback. No footer is part of a tool result in the durable record.

use crate::agent::ModelMessage;
use std::time::Instant;

#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Reading {
    pub context: Option<u64>,
    pub estimated: bool,
    pub window: Option<u64>,
    pub input: Option<u64>,
    pub cached: Option<u64>,
    pub output: Option<u64>,
    pub cost: Option<f64>,
}

pub(crate) struct Meter {
    started: Instant,
    turn: u64,
    reading: Reading,
    tool_turn: bool,
    cache_reset: bool,
}

impl Meter {
    pub(crate) fn new() -> Self {
        Self {
            started: Instant::now(),
            turn: 0,
            reading: Reading::default(),
            tool_turn: false,
            cache_reset: false,
        }
    }

    pub(crate) fn observe(&mut self, reading: Reading, tool_turn: bool) {
        self.turn += 1;
        self.reading = reading;
        self.tool_turn = tool_turn;
        self.cache_reset = false;
    }

    pub(crate) fn reset_cache(&mut self) {
        self.cache_reset = true;
    }

    pub(crate) fn user_turn(&mut self) {
        self.tool_turn = false;
    }

    pub(crate) fn footer(&self) -> Option<String> {
        if self.turn == 0 {
            return None;
        }
        let n = |v: Option<u64>| {
            v.map(|n| {
                if n < 1_000_000_000 {
                    n.to_string()
                } else {
                    format!("{:.2e}", n as f64)
                }
            })
            .unwrap_or_else(|| "unknown".into())
        };
        let Reading {
            context,
            estimated,
            window,
            input,
            cached,
            output,
            cost,
        } = self.reading;
        let cost = cost.filter(|cost| cost.is_finite()).map_or_else(
            || "unknown".into(),
            |cost| {
                if cost == 0.0 {
                    "$0".into()
                } else if (0.00001..1000.0).contains(&cost) {
                    format!("${cost:.5}")
                } else {
                    format!("${cost:.1e}")
                }
            },
        );
        let reset = if self.cache_reset { " cache reset" } else { "" };
        let time = n(Some(self.started.elapsed().as_secs()));
        let estimate = if estimated && context.is_some() {
            "~"
        } else {
            ""
        };
        let fields = [n(context), n(window), n(input), n(cached), n(output)];
        let [ctx, limit, input, cached, out] = &fields;
        let line = format!(
            "[meter] turn {} ctx {estimate}{ctx}/{limit} in {input} cached {cached} out {out} cost {cost} {time}s{reset}",
            n(Some(self.turn))
        );
        // Keep the labels and unknowns even for unusually large counts.
        if line.len() <= 120 {
            Some(line)
        } else {
            let brief = |s: &str| {
                s.parse::<u64>()
                    .ok()
                    .filter(|&n| n >= 100_000)
                    .map(|n| format!("{:.0e}", n as f64))
                    .unwrap_or_else(|| s.to_owned())
            };
            Some(format!(
                "[meter] t{} {estimate}{}/{} in {} cached {} out {} USD {} {}s{reset}",
                brief(&n(Some(self.turn))),
                brief(ctx),
                brief(limit),
                brief(input),
                brief(cached),
                brief(out),
                cost.trim_start_matches('$'),
                brief(&time),
            ))
        }
    }

    /// Apply to an ephemeral request only. The latest real user turn wins
    /// over an earlier result if the operator added input between turns.
    pub(crate) fn append(&self, messages: &mut Vec<ModelMessage>, footer: &str) {
        let target = messages.iter_mut().rev().find_map(|message| match message {
            ModelMessage::ToolResult { output, .. } if self.tool_turn => Some(output),
            ModelMessage::User(text) | ModelMessage::UserImages { text, .. } if !self.tool_turn => {
                Some(text)
            }
            _ => None,
        });
        if let Some(text) = target {
            text.push('\n');
            text.push_str(footer);
        } else {
            messages.push(ModelMessage::User(footer.into()));
        }
    }
}
