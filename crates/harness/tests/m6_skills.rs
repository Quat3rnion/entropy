//! Project skill lifecycle and consumption provenance.

use harness::board::Board;
use harness::skills::{SkillError, SkillStore};
use harness::types::scratch_root;
use uuid::Uuid;

#[test]
fn later_cards_load_automatic_and_requested_revisions() {
    let board = Board::open_in_memory().unwrap();
    let a = board.create_project("A").unwrap();
    let b = board.create_project("B").unwrap();
    let origin = board.create_card(&a.id, "Learn", "", 0, &[]).unwrap();
    let later = board.create_card(&a.id, "Reuse", "", 0, &[]).unwrap();
    let other = board.create_card(&b.id, "Other", "", 0, &[]).unwrap();
    let path = scratch_root().join(format!("m6-skills-{}.db", Uuid::new_v4()));
    let store = SkillStore::open(&path).unwrap();
    let v1 = store
        .publish(
            &board,
            &origin.id,
            "checklist",
            "Record exit status",
            Some("verify"),
        )
        .unwrap();
    let manual = store
        .publish(&board, &origin.id, "manual", "Review prerequisites", None)
        .unwrap();
    store
        .publish(
            &board,
            &other.id,
            "checklist",
            "B-only procedure",
            Some("verify"),
        )
        .unwrap();
    assert_eq!(v1.version, 1);
    assert_eq!(v1.origin_card, origin.id);
    assert_eq!(
        store
            .activate(&board, &later.id, "run-1", "verify patch", &[])
            .unwrap(),
        [v1.clone()]
    );
    assert_eq!(
        store
            .activate(&board, &later.id, "run-2", "review patch", &["manual"])
            .unwrap(),
        [manual]
    );
    assert_eq!(
        store
            .activate(&board, &other.id, "run-B", "verify patch", &[])
            .unwrap()[0]
            .procedure,
        "B-only procedure"
    );
    assert!(matches!(
        store.activate(&board, &other.id, "x", "", &["manual"]),
        Err(SkillError::Unavailable)
    ));

    let v2 = store
        .publish(
            &board,
            &later.id,
            "checklist",
            "Record revision",
            Some("verify"),
        )
        .unwrap();
    assert_eq!(v2.version, 2);
    assert_eq!(
        store
            .activate(&board, &later.id, "run-3", "verify patch", &[])
            .unwrap(),
        [v2]
    );
    store.disable(&board, &later.id, "checklist").unwrap();
    assert!(store
        .activate(&board, &later.id, "disabled", "verify patch", &[])
        .unwrap()
        .is_empty());
    assert!(matches!(
        store.activate(&board, &later.id, "disabled", "", &["checklist"]),
        Err(SkillError::Unavailable)
    ));
    drop(store);

    let store = SkillStore::open(&path).unwrap();
    assert!(store
        .activate(&board, &later.id, "disabled", "verify patch", &[])
        .unwrap()
        .is_empty());
    assert!(matches!(
        store.rollback(&board, &later.id, "checklist", 99),
        Err(SkillError::Unavailable)
    ));
    store.rollback(&board, &later.id, "checklist", 1).unwrap();
    for _ in 0..2 {
        assert_eq!(
            store
                .activate(&board, &later.id, "run-4", "verify patch", &[])
                .unwrap(),
            [v1.clone()]
        );
    }
    let uses = store.consumptions(&board, &later.id, "checklist").unwrap();
    assert!(uses.iter().all(|item| item.card_id == later.id));
    assert_eq!(
        uses.iter()
            .map(|item| (item.run_id.as_str(), item.version))
            .collect::<Vec<_>>(),
        [("run-1", 1), ("run-3", 2), ("run-4", 1)]
    );
    println!("skills: later card consumed revision 1, then 2; disable survived restart; rollback restored 1 and its origin");
}

#[test]
fn skills_list_and_skill_view_isolate_other_projects() {
    use harness::extension_catalog::{ExtensionKind, ExtensionManager, ExtensionScope};
    use harness::profiles::{Profile, ProfileConfig, GENERAL};
    use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
    use harness::workspace::Workspace;
    use serde_json::{json, Value};
    use std::sync::Arc;

    let manager = Arc::new(ExtensionManager::open_in_memory().unwrap());
    let skill_doc =
        "---\nname: secret-b\ndescription: Project B procedure\n---\n# Secret\nProject B only.\n";
    let own_doc =
        "---\nname: own-a\ndescription: Project A procedure\n---\n# Own\nProject A only.\n";
    let user_doc =
        "---\nname: shared-user\ndescription: User procedure\n---\n# Shared\nUser scope.\n";
    let rec_b = manager
        .add_catalog(
            ExtensionKind::Skill,
            "secret-b",
            "operator",
            ExtensionScope::Project("project-b".into()),
            json!({"instructions": skill_doc, "files": {}}),
        )
        .unwrap();
    manager.install(&rec_b.id, true, "reviewed").unwrap();
    manager.set_enabled(&rec_b.id, true).unwrap();
    let rec_a = manager
        .add_catalog(
            ExtensionKind::Skill,
            "own-a",
            "operator",
            ExtensionScope::Project("project-a".into()),
            json!({"instructions": own_doc, "files": {}}),
        )
        .unwrap();
    manager.install(&rec_a.id, true, "reviewed").unwrap();
    manager.set_enabled(&rec_a.id, true).unwrap();
    let rec_u = manager
        .add_catalog(
            ExtensionKind::Skill,
            "shared-user",
            "operator",
            ExtensionScope::User,
            json!({"instructions": user_doc, "files": {}}),
        )
        .unwrap();
    manager.install(&rec_u.id, true, "reviewed").unwrap();
    manager.set_enabled(&rec_u.id, true).unwrap();

    let root = scratch_root().join(format!("m6-skills-iso-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let general_a = Arc::new(Profile {
        id: GENERAL.into(),
        project_id: "project-a".into(),
        archived: false,
        config: ProfileConfig::default(),
    });
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: NetworkPolicy::Offline,
    };

    for profile in [Some(general_a), None] {
        let ctx = ToolContext {
            root: root.clone(),
            workspace: Arc::new(Workspace::new(root.clone())),
            card_id: "card-a".into(),
            owner: "agent".into(),
            services: ToolServices {
                extensions: Some(manager.clone()),
                project: Some("project-a".into()),
                profile,
                ..ToolServices::default()
            },
            board: None,
            journal: None,
        };
        let listed: Value = serde_json::from_str(
            &registry
                .call("skills_list", &json!({}), &ctx, &egress)
                .unwrap()
                .output,
        )
        .unwrap();
        let names: Vec<&str> = listed
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["name"].as_str())
            .collect();
        assert!(
            !names.contains(&"secret-b"),
            "project B skill leaked into project A skills_list: {names:?}"
        );
        assert!(names.contains(&"own-a"), "{names:?}");
        assert!(names.contains(&"shared-user"), "{names:?}");

        assert!(
            registry
                .call(
                    "skill_view",
                    &json!({"name": "secret-b", "scope": "project-b"}),
                    &ctx,
                    &egress,
                )
                .is_err(),
            "skill_view must reject project-b scope from project-a"
        );
        assert!(
            registry
                .call(
                    "skill_view",
                    &json!({"name": "shared-user", "scope": "global"}),
                    &ctx,
                    &egress,
                )
                .is_err(),
            "skill_view must reject scope outside project/user"
        );
        assert!(registry
            .call(
                "skill_view",
                &json!({"name": "own-a", "scope": "project"}),
                &ctx,
                &egress,
            )
            .is_ok());
        assert!(registry
            .call(
                "skill_view",
                &json!({"name": "shared-user", "scope": "user"}),
                &ctx,
                &egress,
            )
            .is_ok());
    }

    std::fs::remove_dir_all(&root).ok();
}
