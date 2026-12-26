//! Compaction must not break the prompt cache. Once a run passes its context
//! budget, the compacted prefix (system prompt, summary and kept messages up
//! to the cut) has to stay stable: a request that does not need a new
//! compaction must resend the previous compacted prefix byte-identical, and a
//! new compaction must reuse the previous summary and only move the boundary
//! forward. Older messages are only ever rewritten through compaction or a
//! checkpoint cut.

use harness::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
    ModelResponse, ProjectPolicy, RunOptions, ToolCall,
};
use harness::chat_model::ChatEvent;
use harness::fixture::DisposableRepo;
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Canonical byte image of one message, for prefix comparison.
fn wire(message: &ModelMessage) -> String {
    match message {
        ModelMessage::System(text) => format!("system\u{1}{text}"),
        ModelMessage::User(text) => format!("user\u{1}{text}"),
        ModelMessage::UserImages { text, images } => {
            format!("user-images\u{1}{text}\u{1}{}", images.len())
        }
        ModelMessage::Assistant { text, tool_calls } => format!(
            "assistant\u{1}{text}\u{1}{}",
            tool_calls
                .iter()
                .map(|call| format!("{} {}", call.name, call.arguments))
                .collect::<Vec<_>>()
                .join("\u{2}")
        ),
        ModelMessage::ToolResult { id, output } => format!("tool\u{1}{id}\u{1}{output}"),
        ModelMessage::Reply(reply) => format!("reply\u{1}{reply:?}"),
        ModelMessage::Context { text, .. } => format!("context\u{1}{text}"),
    }
}

fn wire_all(messages: &[ModelMessage]) -> Vec<String> {
    messages.iter().map(wire).collect()
}

/// The compaction summary of a request, when the request is compacted.
fn summary_of(request: &[String]) -> Option<String> {
    request
        .iter()
        .find(|line| line.starts_with("user\u{1}[context summary] "))
        .cloned()
}

/// A recording model adapter with a fixed context budget. Every request is
/// recorded as its message bytes plus the number of compaction notices seen
/// so far; notices are delivered before the request that triggers them.
struct Recorder {
    replies: Mutex<VecDeque<ModelResponse>>,
    budget: usize,
    requests: Arc<Mutex<Vec<(Vec<String>, usize)>>>,
    compactions: Arc<AtomicUsize>,
}

impl ModelAdapter for Recorder {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Scripted
    }
    fn context_budget(&self) -> Option<usize> {
        Some(self.budget)
    }
    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        self.requests
            .lock()
            .unwrap()
            .push((wire_all(messages), self.compactions.load(Ordering::Relaxed)));
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(AgentError::ScriptExhausted)
    }
}

fn context(repo: &DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-prefix".into(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    }
}

/// A dense single-line message of about `tokens` estimated tokens. Dense
/// lines count one token per byte, so the size is predictable.
fn dense(index: usize, tokens: usize) -> String {
    format!("h{index} {}", "y".repeat(tokens.saturating_sub(4)))
}

fn dense_history(count: usize, tokens: usize) -> Vec<ModelMessage> {
    (0..count)
        .map(|index| ModelMessage::Assistant {
            text: dense(index, tokens),
            tool_calls: Vec::new(),
        })
        .collect()
}

/// One run of `turns` model turns (tool reads, then a final answer) under a
/// fixed context budget. Returns one record per recorded request.
fn run_records(
    name: &str,
    budget: usize,
    goal: &str,
    history: Vec<ModelMessage>,
    turns: usize,
) -> Vec<(Vec<String>, usize)> {
    let repo = DisposableRepo::new(name);
    for turn in 0..turns.saturating_sub(1) {
        repo.write(&format!("data-{turn}.txt"), "payload");
    }
    let requests = Arc::new(Mutex::new(Vec::new()));
    let compactions = Arc::new(AtomicUsize::new(0));
    let mut replies = Vec::new();
    for turn in 0..turns {
        if turn + 1 < turns {
            replies.push(ModelResponse::ToolCalls(vec![ToolCall {
                id: format!("call-{turn}"),
                name: "read".into(),
                arguments: json!({"path": format!("data-{turn}.txt")}),
            }]));
        } else {
            replies.push(ModelResponse::Text("done".into()));
        }
    }
    let recorder = Recorder {
        replies: Mutex::new(replies.into()),
        budget,
        requests: requests.clone(),
        compactions: compactions.clone(),
    };
    let observe = {
        let compactions = compactions.clone();
        move |event: ChatEvent| {
            if let ChatEvent::HarnessNotice(notice) = event {
                let value = serde_json::to_value(&notice).expect("notice serializes");
                if value["kind"] == "compaction" {
                    compactions.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    };
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(recorder)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        goal,
        ProjectPolicy::scripted(),
        &context(&repo),
        RunOptions {
            history: Some(&history),
            observer: Some(&observe),
            ..RunOptions::default()
        },
    )
    .expect("the run finishes");
    let recorded = requests.lock().unwrap().clone();
    recorded
}

/// The budget is passed once at the start: the first request compacts, and
/// every later request must resend that compacted prefix byte-identical
/// because no later request needs a new compaction.
#[test]
fn requests_after_one_compaction_reuse_the_prefix() {
    // Twelve dense history messages (about 300 tokens each) pass the
    // 3000-token budget; the compaction drops the eight oldest and adds a
    // summary. The three later tool turns stay inside the budget, so
    // nothing may rewrite the compacted prefix.
    let records = run_records(
        "prefix-stable",
        3_000,
        "read the data files",
        dense_history(12, 300),
        4,
    );
    let requests: Vec<&Vec<String>> = records.iter().map(|(request, _)| request).collect();
    let compactions: Vec<usize> = records.iter().map(|(_, seen)| *seen).collect();
    assert_eq!(requests.len(), 4, "one request per turn");
    assert_eq!(
        compactions,
        [1, 1, 1, 1],
        "compaction happens once, before the first request"
    );
    assert!(
        summary_of(&requests[0]).is_some(),
        "the first request is compacted"
    );
    for (index, request) in requests.iter().enumerate().skip(1) {
        assert_eq!(
            &request[..requests[0].len()],
            &requests[0][..],
            "request {index} changed the compacted prefix without a new compaction"
        );
    }
}

/// A protected goal already fills the whole budget, so every early request
/// needs a new compaction. The boundary may move forward, but the summary of
/// the first compaction must be reused byte-identical: regenerating it makes
/// every request after the budget miss the prompt cache.
#[test]
fn a_later_compaction_reuses_the_previous_summary() {
    // A protected goal already fills the whole budget, so every early
    // request needs a new compaction. The boundary may move forward, but
    // the summary of the first compaction must be reused byte-identical:
    // regenerating it makes every request after the budget miss the prompt
    // cache.
    let goal = format!("goal-marker {}", "g".repeat(1_494));
    let records = run_records("prefix-summary", 1_200, &goal, dense_history(8, 300), 4);
    let requests: Vec<&Vec<String>> = records.iter().map(|(request, _)| request).collect();
    let compactions: Vec<usize> = records.iter().map(|(_, seen)| *seen).collect();
    assert_eq!(requests.len(), 4, "one request per turn");
    assert_eq!(compactions[0], 1, "the first request compacts");
    assert!(
        compactions[1] >= 2,
        "the budget is still passed, so request 1 compacts again: {compactions:?}"
    );
    let summaries: Vec<Option<String>> =
        requests.iter().map(|request| summary_of(request)).collect();
    for pair in summaries.windows(2) {
        if let (Some(before), Some(after)) = (pair[0].as_ref(), pair[1].as_ref()) {
            assert_eq!(
                after, before,
                "a new compaction regenerated the summary; the prompt cache misses"
            );
        }
    }
}
