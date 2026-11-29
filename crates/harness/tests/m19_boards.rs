use std::path::PathBuf;

use harness::boards::BoardRegistry;
use uuid::Uuid;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(PathBuf::from("/arboretum").join(format!("entropy-m19-boards-{}", Uuid::new_v4())))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn creates_lists_and_gets_unique_boards_with_valid_slugs() {
    let root = Scratch::new();
    let registry = BoardRegistry::open(&root.0).unwrap();
    assert!(root.0.join("boards.db").is_file());
    assert!(registry.list().unwrap().is_empty());
    assert_eq!(registry.get("missing").unwrap(), None);

    let board = registry.create("0-ops_team", "Operations").unwrap();
    assert_eq!(board.slug, "0-ops_team");
    assert_eq!(board.name, "Operations");
    assert_eq!(board.tenant, None);
    assert_eq!(board.db_path, root.0.join("boards/0-ops_team/board.db"));
    assert!(!board.db_path.exists());
    assert_eq!(registry.get("0-ops_team").unwrap(), Some(board.clone()));
    assert!(registry.create("0-ops_team", "Replacement").is_err());

    let too_long = "a".repeat(65);
    for slug in [
        "",
        "-ops",
        "_ops",
        "Ops",
        "..",
        "../ops",
        "ops/team",
        r"ops\team",
        "ops team",
        "ops\u{00e9}",
        too_long.as_str(),
    ] {
        assert!(registry.create(slug, "Invalid").is_err(), "{slug:?}");
    }
    assert_eq!(registry.list().unwrap(), vec![board]);
    for slug in ["a".to_string(), "a".repeat(64)] {
        assert_eq!(registry.create(&slug, "Boundary").unwrap().slug, slug);
    }
}

#[test]
fn persists_the_registry_and_current_selection_across_reopen() {
    let root = Scratch::new();
    let registry = BoardRegistry::open(&root.0).unwrap();
    assert_eq!(registry.current().unwrap(), None);
    let ops = registry.create("ops", "Operations").unwrap();
    let dev = registry.create("dev", "Development").unwrap();
    assert_eq!(registry.current().unwrap(), None);
    registry.set_current("ops").unwrap();
    assert_eq!(registry.current().unwrap(), Some(ops.clone()));
    registry.set_current("dev").unwrap();
    assert!(registry.set_current("missing").is_err());
    drop(registry);

    let reopened = BoardRegistry::open(&root.0).unwrap();
    assert_eq!(reopened.list().unwrap(), vec![dev.clone(), ops]);
    assert_eq!(reopened.current().unwrap(), Some(dev));
    assert!(reopened.create("dev", "Replacement").is_err());
}

#[test]
fn persists_tenants_and_applies_soft_visibility() {
    let root = Scratch::new();
    let registry = BoardRegistry::open(&root.0).unwrap();
    let unassigned = registry.create("ops", "Operations").unwrap();
    assert!(registry.visible(&unassigned, None));
    assert!(registry.visible(&unassigned, Some("team-a")));
    assert!(registry.set_tenant("missing", Some("team-a")).is_err());
    let assigned = registry.set_tenant("ops", Some("team-a")).unwrap();
    assert_eq!(assigned.tenant.as_deref(), Some("team-a"));
    assert!(registry.visible(&assigned, None));
    assert!(registry.visible(&assigned, Some("team-a")));
    assert!(!registry.visible(&assigned, Some("team-b")));
    drop(registry);

    let reopened = BoardRegistry::open(&root.0).unwrap();
    assert_eq!(reopened.get("ops").unwrap(), Some(assigned));
    assert_eq!(reopened.set_tenant("ops", None).unwrap(), unassigned);
    assert_eq!(reopened.list().unwrap(), vec![unassigned]);
}
