use harness::leases::{LeaseError, LeaseRegistry};
use harness::types::scratch_root;
use std::fs;
use std::process::Command;
use uuid::Uuid;

#[test]
fn active_lease_survives_reopen() {
    let path = scratch_root().join(format!("m10-leases-{}.db", Uuid::new_v4()));
    let lease = {
        let registry = LeaseRegistry::open(&path).unwrap();
        registry.register("src/app.rs", "old-owner", std::process::id())
    };

    let registry = LeaseRegistry::open(&path).unwrap();
    assert!(registry.alive(&lease.path));
    assert!(!registry.is_fenced(&lease.path));
    assert!(registry.fence(&lease.path, Uuid::new_v4()).is_err());
    assert!(!registry.is_fenced(&lease.path));
    registry.fence(&lease.path, lease.token).unwrap();
    assert!(registry.is_fenced(&lease.path));
    drop(registry);
    fs::remove_file(path).unwrap();
}

#[test]
fn durable_handoff_requires_a_dead_writer_and_its_fence() {
    let path = scratch_root().join(format!("m10-handoff-{}.db", Uuid::new_v4()));
    let registry = LeaseRegistry::open(&path).unwrap();
    let mut writer = Command::new("sleep").arg("60").spawn().unwrap();
    let lease = registry.register("app.rs", "old-owner", writer.id());
    let live_guard = registry.guard_handoff(&lease.path);
    writer.kill().unwrap();
    writer.wait().unwrap();

    assert!(matches!(live_guard, Err(LeaseError::OwnerAlive { .. })));
    assert!(!registry.alive(&lease.path));
    assert!(matches!(
        registry.guard_handoff(&lease.path),
        Err(LeaseError::Unfenced { .. })
    ));
    registry.fence(&lease.path, lease.token).unwrap();
    drop(registry);

    let registry = LeaseRegistry::open(&path).unwrap();
    assert!(registry.is_fenced(&lease.path));
    assert!(registry.guard_handoff(&lease.path).is_ok());

    let replacement = registry.register(&lease.path, "new-owner", std::process::id());
    assert_ne!(replacement.token, lease.token);
    assert!(!registry.is_fenced(&lease.path));
    assert!(registry.fence(&lease.path, lease.token).is_err());
    registry.fence(&lease.path, replacement.token).unwrap();
    assert!(registry.is_fenced(&lease.path));
    assert!(matches!(
        registry.guard_handoff(&lease.path),
        Err(LeaseError::OwnerAlive { .. })
    ));
    drop(registry);
    fs::remove_file(path).unwrap();
}
