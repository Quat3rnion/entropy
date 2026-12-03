//! Agent identity registry acceptance tests.

use harness::agents::{AgentDefinition, AgentRegistry, AgentScope};
use harness::types::scratch_root;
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
fn preserves_named_and_orchestrator_definitions_across_reopen() {
    let root = scratch_root();
    fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("entropy-m9-agents-{}.db", Uuid::new_v4()));
    let mut worker = definition("worker", AgentScope::Project("entropy".into()));
    worker.tool_allow = vec!["read".into(), "edit:claimed".into(), "search/*".into()];
    let custom = definition("lead", AgentScope::Global);

    {
        let registry = AgentRegistry::open(&path).unwrap();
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
