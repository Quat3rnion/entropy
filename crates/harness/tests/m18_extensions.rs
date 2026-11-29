use harness::extension_catalog::{
    ExtensionKind, ExtensionManager, ExtensionScope, ExtensionStatus,
};
use serde_json::json;
use std::path::Path;
use uuid::Uuid;

#[test]
fn catalog_entry_requires_trust_before_install_and_keeps_config_when_disabled() {
    let manager = ExtensionManager::open_in_memory().unwrap();
    let entry = manager
        .add_catalog(
            ExtensionKind::Skill,
            "review",
            "local:review",
            ExtensionScope::User,
            json!({"instructions": "Read the diff."}),
        )
        .unwrap();
    assert_eq!(entry.status, ExtensionStatus::Available);
    assert!(!entry.trusted);
    assert!(entry.installed_at.is_none());
    assert!(entry.note.is_empty());
    assert_eq!(
        manager
            .list(Some("user"), Some(ExtensionKind::Skill))
            .unwrap(),
        vec![entry.clone()]
    );

    assert!(manager.install(&entry.id, false, "Reviewed").is_err());
    assert!(manager.install(&entry.id, true, " \t").is_err());
    assert!(manager.set_enabled(&entry.id, true).is_err());
    assert_eq!(manager.list(None, None).unwrap(), vec![entry.clone()]);

    let installed = manager
        .install(&entry.id, true, "Reviewed the instructions")
        .unwrap();
    assert_eq!(installed.status, ExtensionStatus::Installed);
    assert!(installed.trusted);
    assert_eq!(installed.note, "Reviewed the instructions");
    assert!(installed.installed_at.is_some());

    let enabled = manager.set_enabled(&entry.id, true).unwrap();
    assert_eq!(enabled.status, ExtensionStatus::Enabled);
    let disabled = manager.set_enabled(&entry.id, false).unwrap();
    assert_eq!(disabled.status, ExtensionStatus::Disabled);
    assert_eq!(disabled.config, entry.config);
    assert_eq!(disabled.installed_at, installed.installed_at);
    assert_eq!(disabled.note, installed.note);
    assert_eq!(manager.list(None, None).unwrap(), vec![disabled]);

    manager.remove(&entry.id).unwrap();
    assert!(manager.list(None, None).unwrap().is_empty());
    assert!(manager.set_enabled(&entry.id, true).is_err());
}

#[test]
fn test_checks_configuration_without_loading_or_connecting() {
    let manager = ExtensionManager::open_in_memory().unwrap();
    for (kind, name, config) in [
        (
            ExtensionKind::Skill,
            "review",
            json!({"instructions": "Read the diff."}),
        ),
        (
            ExtensionKind::Mcp,
            "local server",
            json!({"command": "/no-such-directory/entropy-mcp"}),
        ),
        (
            ExtensionKind::Mcp,
            "remote server",
            json!({"url": "https://example.invalid/mcp"}),
        ),
    ] {
        let entry = manager
            .add_catalog(kind, name, "catalog", ExtensionScope::User, config)
            .unwrap();
        let checked = manager.test(&entry.id).unwrap();
        assert_eq!(checked.id, entry.id);
        assert!(checked.ok, "{}", checked.detail);
        assert!(checked.detail.contains("only"));
        let installed = manager.install(&entry.id, true, "Reviewed").unwrap();
        assert_eq!(installed.config, entry.config);
        assert!(manager.test(&entry.id).unwrap().ok);
        assert!(manager.list(None, None).unwrap().contains(&installed));
    }
    assert!(manager.test("unknown").is_err());
}

#[test]
fn test_reports_invalid_shapes_and_shell_metacharacters() {
    let manager = ExtensionManager::open_in_memory().unwrap();
    for (index, (kind, config, detail)) in [
        (ExtensionKind::Skill, json!({}), "instructions"),
        (
            ExtensionKind::Skill,
            json!({"instructions": " \n"}),
            "instructions",
        ),
        (ExtensionKind::Mcp, json!({}), "command or url"),
        (ExtensionKind::Mcp, json!({"url": false}), "url"),
        (
            ExtensionKind::Mcp,
            json!({"command": null, "url": "https://example.invalid/mcp"}),
            "command",
        ),
        (
            ExtensionKind::Mcp,
            json!({"command": "server &", "url": "https://example.invalid/mcp"}),
            "shell metacharacters",
        ),
        (
            ExtensionKind::Mcp,
            json!({"command": "server\nother"}),
            "shell metacharacters",
        ),
        (
            ExtensionKind::Mcp,
            json!({"command": "server --stdio"}),
            "whitespace",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let entry = manager
            .add_catalog(
                kind,
                &format!("entry {index}"),
                "catalog",
                ExtensionScope::User,
                config,
            )
            .unwrap();
        let checked = manager.test(&entry.id).unwrap();
        assert!(!checked.ok, "{}", checked.detail);
        assert!(checked.detail.contains(detail), "{}", checked.detail);
        assert!(manager.list(None, None).unwrap().contains(&entry));
    }
}

#[test]
fn names_are_unique_per_scope_and_kind_and_records_survive_reopen() {
    let path = Path::new("/arboretum").join(format!("m18-extensions-{}.sqlite", Uuid::new_v4()));
    let manager = ExtensionManager::open(&path).unwrap();
    let scope = ExtensionScope::Project("project-a".into());
    let added = manager
        .add_catalog(
            ExtensionKind::Mcp,
            "tools",
            "local",
            scope.clone(),
            json!({"command": "mcp-server", "args": ["--stdio"]}),
        )
        .unwrap();
    let other = ExtensionManager::open(&path).unwrap();
    assert!(other
        .add_catalog(
            ExtensionKind::Mcp,
            "tools",
            "different-source",
            scope.clone(),
            json!({"url": "https://example.invalid/mcp"}),
        )
        .unwrap_err()
        .contains("already exists"));
    let skill = other
        .add_catalog(
            ExtensionKind::Skill,
            "tools",
            "catalog",
            scope,
            json!({"instructions": "Read the tools documentation."}),
        )
        .unwrap();
    let user = other
        .add_catalog(
            ExtensionKind::Mcp,
            "tools",
            "catalog",
            ExtensionScope::User,
            json!({"url": "https://example.invalid/mcp"}),
        )
        .unwrap();
    manager.install(&added.id, true, "Reviewed config").unwrap();
    let disabled = manager.set_enabled(&added.id, false).unwrap();
    drop(other);
    drop(manager);

    let reopened = ExtensionManager::open(&path).unwrap();
    assert_eq!(reopened.list(None, None).unwrap().len(), 3);
    assert_eq!(
        reopened
            .list(Some("project-a"), Some(ExtensionKind::Mcp))
            .unwrap(),
        vec![disabled]
    );
    assert_eq!(
        reopened
            .list(Some("project:project-a"), Some(ExtensionKind::Skill))
            .unwrap(),
        vec![skill]
    );
    assert_eq!(reopened.list(Some("user"), None).unwrap(), vec![user]);
    assert!(reopened.list(Some("project-b"), None).unwrap().is_empty());
    assert!(reopened.test(&added.id).unwrap().ok);
    reopened.remove(&added.id).unwrap();
    drop(reopened);

    let reopened = ExtensionManager::open(&path).unwrap();
    assert!(reopened.test(&added.id).is_err());
    assert_eq!(reopened.list(None, None).unwrap().len(), 2);
    drop(reopened);
    std::fs::remove_file(path).unwrap();
}
