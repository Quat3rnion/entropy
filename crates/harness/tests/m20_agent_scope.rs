//! Agent registry scope acceptance tests.

use harness::agents::{AgentDefinition, AgentRegistry, AgentScope};

fn definition(name: &str, scope: AgentScope) -> AgentDefinition {
    AgentDefinition {
        name: name.into(),
        soul_md: format!("# {name}"),
        system_prompt: format!("Follow the {name} instructions."),
        model: "local/test".into(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec!["read".into()],
        scope,
    }
}

fn project(id: &str) -> AgentScope {
    AgentScope::Project(id.into())
}

fn scratch_database() -> std::path::PathBuf {
    let root = harness::types::scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    root.join(format!(
        "entropy-m20-agent-scope-{}.db",
        uuid::Uuid::new_v4()
    ))
}

#[test]
fn named_global_agent_is_inherited_by_two_projects() {
    let registry = AgentRegistry::open_in_memory().unwrap();
    let global = definition("reviewer", AgentScope::Global);
    assert_eq!(registry.upsert_global(&global).unwrap(), global);
    assert_eq!(registry.global_agents().unwrap(), [global.clone()]);
    assert_eq!(
        registry.list_for_project("alpha").unwrap(),
        [global.clone()]
    );
    assert_eq!(registry.list_for_project("beta").unwrap(), [global]);
}

#[test]
fn concurrent_create_in_separate_scopes_saves_only_one_named_identity() {
    let path = scratch_database();
    let global = definition("reviewer", AgentScope::Global);
    let alpha = definition("reviewer", project("alpha"));
    let first = AgentRegistry::open(&path).unwrap();
    let second = AgentRegistry::open(&path).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let register = |registry: &AgentRegistry, def: &AgentDefinition| {
        barrier.wait();
        registry.create_named(def)
    };
    let (global_result, alpha_result) = std::thread::scope(|scope| {
        let t = scope.spawn(|| register(&first, &global));
        let alpha_result = register(&second, &alpha);
        (t.join().unwrap(), alpha_result)
    });
    let winner = match (global_result, alpha_result) {
        (Ok(winner), Err(err)) | (Err(err), Ok(winner)) => {
            assert!(err.contains("already in use"), "{err}");
            winner
        }
        other => panic!("expected one registration to succeed: {other:?}"),
    };
    assert_eq!(first.list().unwrap(), [winner.clone()]);
    assert_eq!(second.resolve("reviewer", "alpha").unwrap(), Some(winner));
    drop((first, second));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn project_overrides_replace_globals_without_crossing_projects() {
    let registry = AgentRegistry::open_in_memory().unwrap();
    let global = definition("reviewer", AgentScope::Global);
    let other_global = definition("writer", AgentScope::Global);
    let alpha = definition("reviewer", project("alpha"));
    let beta = definition("reviewer", project("beta"));
    let alpha_only = definition("builder", project("alpha"));
    registry.upsert_global(&global).unwrap();
    registry.upsert_global(&other_global).unwrap();
    registry.upsert(&alpha).unwrap();
    registry.upsert(&beta).unwrap();
    registry.upsert(&alpha_only).unwrap();

    assert_eq!(
        registry.list_for_project("alpha").unwrap(),
        [alpha.clone(), other_global.clone(), alpha_only]
    );
    assert_eq!(
        registry.list_for_project("beta").unwrap(),
        [beta.clone(), other_global]
    );
    assert_eq!(registry.resolve("reviewer", "alpha").unwrap(), Some(alpha));
    assert_eq!(registry.resolve("reviewer", "beta").unwrap(), Some(beta));
    assert_eq!(
        registry.resolve("reviewer", "charlie").unwrap(),
        Some(global)
    );
    assert_eq!(registry.resolve("builder", "beta").unwrap(), None);
}

#[test]
fn removes_only_the_requested_scope() {
    let registry = AgentRegistry::open_in_memory().unwrap();
    let global = definition("reviewer", AgentScope::Global);
    let alpha = definition("reviewer", project("alpha"));
    let beta = definition("reviewer", project("beta"));
    registry.upsert_global(&global).unwrap();
    registry.upsert(&alpha).unwrap();
    registry.upsert(&beta).unwrap();

    registry.remove("reviewer", project("alpha")).unwrap();
    assert_eq!(registry.resolve("reviewer", "alpha").unwrap(), Some(global));
    registry.remove("reviewer", AgentScope::Global).unwrap();
    assert!(registry.global_agents().unwrap().is_empty());
    assert_eq!(registry.resolve("reviewer", "alpha").unwrap(), None);
    assert_eq!(registry.resolve("reviewer", "beta").unwrap(), Some(beta));
}

#[test]
fn rejects_duplicate_global_registration_and_invalid_scopes() {
    let registry = AgentRegistry::open_in_memory().unwrap();
    let global = definition("reviewer", AgentScope::Global);
    registry.upsert_global(&global).unwrap();
    let mut duplicate = global.clone();
    duplicate.model = "local/replacement".into();
    assert!(registry.upsert_global(&duplicate).is_err());
    assert!(registry
        .upsert_global(&definition("reviewer", project("alpha")))
        .is_err());
    for blank in ["", " \t\n"] {
        assert!(registry
            .upsert(&definition("reviewer", project(blank)))
            .is_err());
        assert!(registry.list_for_project(blank).is_err());
        assert!(registry.resolve("reviewer", blank).is_err());
        assert!(registry.remove("reviewer", project(blank)).is_err());
    }
    assert_eq!(registry.global_agents().unwrap(), [global]);
}

#[test]
fn singleton_and_named_orchestrator_stay_separate_across_reopen() {
    let path = scratch_database();
    let named = definition("orchestrator", AgentScope::Global);
    let singleton = definition("coordinator", AgentScope::Global);
    let alpha = definition("orchestrator", project("alpha"));

    {
        let registry = AgentRegistry::open(&path).unwrap();
        let builtin = registry.global().unwrap();
        assert_eq!(builtin.name, "orchestrator");
        assert!(registry.global_agents().unwrap().is_empty());
        assert_eq!(registry.resolve("orchestrator", "alpha").unwrap(), None);

        registry.upsert(&named).unwrap();
        assert_eq!(registry.get("orchestrator").unwrap(), Some(named.clone()));
        assert!(registry.global_agents().unwrap().is_empty());
        registry.upsert_global(&named).unwrap();
        assert_eq!(registry.global().unwrap(), builtin);

        registry.set_global(&singleton).unwrap();
        registry.upsert(&alpha).unwrap();
    }
    {
        let registry = AgentRegistry::open(&path).unwrap();
        assert_eq!(registry.global().unwrap(), singleton);
        assert_eq!(registry.global_agents().unwrap(), [named.clone()]);
        assert_eq!(registry.resolve("coordinator", "alpha").unwrap(), None);
        assert_eq!(
            registry.resolve("orchestrator", "alpha").unwrap(),
            Some(alpha)
        );
        assert_eq!(
            registry.resolve("orchestrator", "beta").unwrap(),
            Some(named)
        );

        registry.remove("orchestrator", AgentScope::Global).unwrap();
        assert_eq!(registry.global().unwrap(), singleton);
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn opens_a_legacy_database_without_losing_definitions() {
    let path = scratch_database();
    let old_global = definition("reviewer", AgentScope::Global);
    let old_project = definition("worker", project("alpha"));
    let old_singleton = definition("lead", AgentScope::Global);

    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE agent_definitions (
                slot TEXT PRIMARY KEY NOT NULL,
                definition TEXT NOT NULL
            );",
        )
        .unwrap();
        for (slot, definition) in [
            ("", &old_singleton),
            ("reviewer", &old_global),
            ("worker", &old_project),
        ] {
            db.execute(
                "INSERT INTO agent_definitions VALUES (?1, ?2)",
                rusqlite::params![slot, serde_json::to_string(definition).unwrap()],
            )
            .unwrap();
        }
    }

    for _ in 0..2 {
        let registry = AgentRegistry::open(&path).unwrap();
        assert_eq!(registry.global().unwrap(), old_singleton);
        assert_eq!(
            registry.list().unwrap(),
            [old_global.clone(), old_project.clone()]
        );
        assert!(registry.global_agents().unwrap().is_empty());
        assert_eq!(
            registry.list_for_project("alpha").unwrap(),
            [old_project.clone()]
        );
        assert!(registry.list_for_project("beta").unwrap().is_empty());
    }
    std::fs::remove_file(path).unwrap();
}
