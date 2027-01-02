use super::*;

#[cfg(test)]
#[test]
fn exact_child_approval_releases_its_only_model_slot() {
    use crate::concurrency::{ConcurrencyGate, Permit};
    struct Adapter<'a>(std::sync::Mutex<Option<Permit<'a>>>);
    impl ModelAdapter for Adapter<'_> {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Local
        }
        fn infer(&self, _: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            unreachable!()
        }
        fn yield_provider(&self) {
            drop(self.0.lock().unwrap().take());
        }
    }
    let gate = ConcurrencyGate::open_in_memory().unwrap();
    gate.set_limit("local", Some(1)).unwrap();
    let adapter = Adapter(std::sync::Mutex::new(Some(
        gate.try_acquire("local").unwrap(),
    )));
    assert!(gate.try_acquire("local").is_err());
    release_provider_for_approval(crate::run_context::RunKind::Child, true, &adapter);
    assert!(gate.try_acquire("local").is_ok());
}

#[cfg(test)]
#[test]
fn worker_prompts_carry_the_entropy_rule_and_chat_prompts_do_not_duplicate_it() {
    use crate::board::Board;
    use crate::fixture::DisposableRepo;
    use crate::journal::Journal;
    use crate::tools::ToolServices;
    use crate::workspace::Workspace;
    use std::sync::Arc;

    #[derive(Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<ModelMessage>>>);

    impl ModelAdapter for Capture {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            self.0.lock().unwrap().extend_from_slice(messages);
            Ok(ModelResponse::Text("done".to_string()))
        }
    }

    fn system_of(capture: &Capture) -> String {
        capture
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|message| match message {
                ModelMessage::System(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn run_with(kind: crate::run_context::RunKind) -> String {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let loop_ = AgentLoop::new(
            InferenceRouter::new(vec![Box::new(Capture(seen.clone()))]),
            ToolRegistry::builtins(),
        );
        let repo = DisposableRepo::new("agent-entropy-rule");
        let ctx = ToolContext {
            root: repo.root.clone(),
            workspace: Arc::new(Workspace::new(repo.root.clone())),
            card_id: "card-1".to_string(),
            owner: "worker".to_string(),
            services: ToolServices::default(),
            board: Some(Arc::new(Board::open_in_memory().unwrap())),
            journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
        };
        let identity = RunIdentity::new(
            crate::platform::PlatformCapabilities::default(),
            "project",
            "worker",
            None,
            "card-1",
        );
        let context = match kind {
            crate::run_context::RunKind::Chat => RunContext::chat(identity, None, false, &[], &[]),
            _ => RunContext::card(identity, None, false, &[], &[]),
        };
        loop_
            .run_with_instructions(
                "Inspect the project",
                ProjectPolicy::scripted(),
                &ctx,
                &context,
                RunOptions::default(),
                None,
            )
            .expect("the scripted run finishes");
        system_of(&Capture(seen))
    }

    let card = run_with(crate::run_context::RunKind::Card);
    assert!(
        card.contains(
            "Entropy's own state and configuration: use the Entropy tools in your schemas"
        ),
        "card worker prompt lacks the entropy rule: {card}"
    );
    assert!(
        card.contains("say so and stop"),
        "card worker prompt lacks the stop rule"
    );
    assert!(
        card.contains("Trust an applied edit"),
        "card worker prompt lacks the edit-trust rule: {card}"
    );
    // Chat prompts carry the full guide through their own prompt sections,
    // not the worker rule, so the rule is not duplicated there.
    let chat = run_with(crate::run_context::RunKind::Chat);
    assert!(
        !chat.contains("use the Entropy tools in your schemas"),
        "chat prompt duplicates the worker rule"
    );
    assert!(
        !chat.contains("Trust an applied edit"),
        "chat prompt duplicates the edit-trust rule"
    );
}

#[cfg(test)]
mod transcript_recording_tests {
    use super::record_tool;
    use crate::sessions::SessionRegistry;

    fn recorded(name: &str, id: &str, output: &str) -> Vec<String> {
        let registry = SessionRegistry::open_in_memory().unwrap();
        let session = registry.create("general", "proj", "goal").unwrap();
        record_tool(
            Some(&registry),
            Some(&session.id),
            &super::ToolCall {
                name: name.into(),
                id: id.into(),
                arguments: serde_json::json!({}),
            },
            &std::sync::Mutex::new(std::collections::HashSet::from(["finished".into()])),
            output,
            None,
            1 as u64,
        );
        registry
            .transcript(&session.id)
            .unwrap()
            .into_iter()
            .map(|entry| entry.text)
            .collect()
    }

    #[test]
    fn only_finished_child_calls_replace_the_tool_entry() {
        assert!(recorded("task", "finished", "answer with a new link format").is_empty());
        assert_eq!(
            recorded(
                "task",
                "invalid",
                "error: workspace error: task requires a project"
            )
            .len(),
            1
        );
    }

    #[test]
    fn link_wording_never_hides_other_tools() {
        let entries = recorded(
            "shell",
            "finished",
            "child said:\n\nfull transcript: session ses-child",
        );
        assert_eq!(
            entries.len(),
            1,
            "an unrelated tool result must stay recorded"
        );
    }
}

#[cfg(test)]
#[test]
fn parallel_path_conflict_normalizes_lexical_segments() {
    let tools = ToolRegistry::builtins();
    let calls = vec![
        ToolCall {
            id: "1".into(),
            name: "read".into(),
            arguments: serde_json::json!({"path": "./src/sub/../lib.rs"}),
        },
        ToolCall {
            id: "2".into(),
            name: "attributed_edit".into(),
            arguments: serde_json::json!({"path": "src//lib.rs", "old_string": "a", "new_string": "b"}),
        },
    ];
    assert!(
        parallel_path_conflict(&calls, &tools),
        "lexically identical paths with read+write must conflict"
    );
    let two_reads = vec![
        ToolCall {
            id: "1".into(),
            name: "read".into(),
            arguments: serde_json::json!({"path": "./src/sub/../lib.rs"}),
        },
        ToolCall {
            id: "2".into(),
            name: "read".into(),
            arguments: serde_json::json!({"path": "src//lib.rs"}),
        },
    ];
    assert!(
        !parallel_path_conflict(&two_reads, &tools),
        "two reads to the same normalized path may run in parallel"
    );
}
