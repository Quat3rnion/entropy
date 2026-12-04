//! Agent identity registry acceptance tests.

use harness::agents::{AgentDefinition, AgentRegistry, AgentScope};
use harness::board::CardStatus;
use harness::compaction::estimate_tokens;
use harness::profiles::MemoryMode;
use harness::sandbox::ProjectSettings;
use harness::tool_permissions::ToolPermission;
use harness::types::scratch_root;
use harness::verifier::CheckOutcome;
use serde_json::Value;
use std::fs;
use uuid::Uuid;

fn definition(name: &str, scope: AgentScope) -> AgentDefinition {
    AgentDefinition {
        name: name.into(),
        soul_md: format!("# {name}\nKeep work within your role."),
        system_prompt: format!("Follow the {name} instructions."),
        model: format!("local/{name}"),
        planner_model: None,
        editor_model: None,
        tool_allow: vec!["read".into(), "board".into()],
        scope,
    }
}

#[test]
fn stores_distinct_named_identities_and_replaces_by_name() {
    let registry = AgentRegistry::open_in_memory().unwrap();
    let reviewer = definition("reviewer", AgentScope::Global);
    let mut worker = definition("worker", AgentScope::Project("entropy".into()));
    worker.tool_allow = vec!["search/*".into(), "read".into(), "write:owned".into()];

    assert_eq!(registry.get("unknown").unwrap(), None);
    registry.upsert(&worker).unwrap();
    registry.upsert(&reviewer).unwrap();
    assert_ne!(reviewer.soul_md, worker.soul_md);
    assert_ne!(reviewer.system_prompt, worker.system_prompt);
    assert_eq!(registry.get("worker").unwrap(), Some(worker.clone()));
    assert_eq!(registry.list().unwrap(), [reviewer.clone(), worker.clone()]);

    worker.system_prompt = "Write only in claimed files.".into();
    worker.tool_allow.clear();
    registry.upsert(&worker).unwrap();
    assert_eq!(registry.list().unwrap(), [reviewer, worker]);
}

#[test]
fn rejects_blank_names_and_system_prompts() {
    let registry = AgentRegistry::open_in_memory().unwrap();
    let valid = definition("reviewer", AgentScope::Global);
    registry.upsert(&valid).unwrap();

    for blank in ["", " \t\n"] {
        let mut invalid = valid.clone();
        invalid.name = blank.into();
        assert!(registry.upsert(&invalid).is_err());

        let mut invalid = valid.clone();
        invalid.system_prompt = blank.into();
        assert!(registry.upsert(&invalid).is_err());
    }

    assert_eq!(registry.list().unwrap(), [valid]);
}

#[test]
fn orchestrator_defaults_to_builtin_and_accepts_only_valid_global_overrides() {
    let registry = AgentRegistry::open_in_memory().unwrap();
    let builtin = registry.global().unwrap();
    assert_eq!(builtin.name, "orchestrator");
    assert_eq!(builtin.scope, AgentScope::Global);
    assert!(builtin.soul_md.starts_with("# Orchestrator\n"));
    assert!(!builtin.system_prompt.trim().is_empty());

    let named = definition("orchestrator", AgentScope::Global);
    registry.upsert(&named).unwrap();
    assert_eq!(registry.global().unwrap(), builtin);

    let custom = definition("lead", AgentScope::Global);
    registry.set_global(&custom).unwrap();
    assert_eq!(registry.global().unwrap(), custom);
    assert_eq!(registry.get("lead").unwrap(), None);
    assert_eq!(registry.get("").unwrap(), None);
    assert_eq!(registry.list().unwrap(), [named]);

    let project = definition("lead", AgentScope::Project("entropy".into()));
    assert!(registry.set_global(&project).is_err());
    let mut blank_prompt = custom.clone();
    blank_prompt.system_prompt.clear();
    assert!(registry.set_global(&blank_prompt).is_err());
    assert_eq!(registry.global().unwrap(), custom);

    let replacement = definition("coordinator", AgentScope::Global);
    registry.set_global(&replacement).unwrap();
    assert_eq!(registry.global().unwrap(), replacement);
}

#[test]
fn built_in_orchestrator_loads_the_tracked_prompt() {
    let registry = AgentRegistry::open_in_memory().unwrap();
    let orchestrator = registry.global().unwrap();
    assert_eq!(
        orchestrator.system_prompt,
        include_str!("../prompts/orchestrator.md")
    );
    assert_eq!(
        orchestrator.soul_md,
        include_str!("../prompts/orchestrator-soul.md")
    );
}

fn orchestrator_prompt() -> String {
    let orchestrator = AgentRegistry::open_in_memory().unwrap().global().unwrap();
    format!("{}\n\n{}", orchestrator.soul_md, orchestrator.system_prompt)
}

#[test]
fn orchestrator_prompt_names_only_catalogued_identifiers() {
    let prompt = orchestrator_prompt();
    let spans: Vec<_> = prompt.split('`').collect();
    assert_eq!(spans.len() % 2, 1, "unclosed backtick");
    let identifiers: Vec<_> = spans.into_iter().skip(1).step_by(2).collect();
    for required in [
        "board_inspect",
        "board_create_card",
        "board_update_card",
        "board_comment",
        "board_move_card",
        "board_ready_card",
        "board_link",
        "board_archive_card",
        "delegate",
        "task",
        "runbook",
    ] {
        assert!(identifiers.contains(&required), "missing `{required}`");
    }

    let tools = harness::tools::schemas();
    let settings = serde_json::to_value(ProjectSettings::default()).unwrap();
    let commands = harness::slash_commands::catalog();
    for id in identifiers {
        let name = Value::String(id.into());
        assert!(
            tools.iter().any(|tool| tool["name"] == name)
                || commands.iter().any(|(command, _)| *command == id)
                || serde_json::from_value::<CardStatus>(name.clone()).is_ok()
                || serde_json::from_value::<ToolPermission>(name.clone()).is_ok()
                || serde_json::from_value::<MemoryMode>(name).is_ok()
                || settings.get(id).is_some()
                || id == harness::server::check_display(Some(CheckOutcome::NotRun)),
            "unknown orchestrator prompt identifier `{id}`"
        );
    }
}

#[test]
fn orchestrator_prompt_and_soul_fit_the_context_budget() {
    let estimate = estimate_tokens(&orchestrator_prompt());
    // Keep margin below 1,500 model tokens. The evidence records an exact
    // count with a small local model's tokenizer, without a test dependency.
    assert!(
        estimate <= 1200,
        "{estimate} estimated tokens (budget: 1200)"
    );
}

#[test]
fn preserves_named_and_orchestrator_definitions_across_reopen() {
    let root = scratch_root();
    fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("entropy-m9-agents-{}.db", Uuid::new_v4()));
    let mut worker = definition("worker", AgentScope::Project("entropy".into()));
    worker.tool_allow = vec!["read".into(), "edit:claimed".into(), "search/*".into()];
    let custom = definition("lead", AgentScope::Global);

    {
        let registry = AgentRegistry::open(&path).unwrap();
        assert_eq!(registry.global().unwrap().name, "orchestrator");
        registry.upsert(&worker).unwrap();
        registry.set_global(&custom).unwrap();
    }

    {
        let registry = AgentRegistry::open(&path).unwrap();
        assert_eq!(registry.get("worker").unwrap(), Some(worker.clone()));
        assert_eq!(registry.list().unwrap(), [worker]);
        assert_eq!(registry.global().unwrap(), custom);
    }

    fs::remove_file(path).unwrap();
}
