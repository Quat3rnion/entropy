//! M1.5 gate: kill an owner while its child is alive, block reassignment
//! until the writer is dead, then hand off and reconstruct both cards.

use harness::attribution::reconstruct;
use harness::fixture::DisposableRepo;
use harness::leases::{LeaseError, LeaseRegistry};
use harness::types::scratch_root;
use harness::workspace::Workspace;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;
use uuid::Uuid;

const OLD: &str = "pub fn add(a: i32, b: i32) -> i32 { a + b } // OLD-CARD\n";
const NEW: &str = "pub fn add(a: i32, b: i32) -> i32 { a + b } // NEW-CARD\n";

fn checkout(repo: &DisposableRepo, label: &str) -> PathBuf {
    let path = scratch_root().join(format!("{label}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    repo.git_ok(&[
        "worktree",
        "add",
        "--detach",
        path.to_str().unwrap(),
        "HEAD",
    ]);
    path
}

fn git_diff(dir: &PathBuf) -> String {
    let out = Command::new("git")
        .args(["diff", "--", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn dead_owner_hands_off_without_a_stale_write() {
    let repo = DisposableRepo::new("m1-5-handoff");
    let ws = repo.workspace();
    let claim = ws.claim("app.rs", "old-owner").unwrap();
    ws.edit("card-old", "app.rs", "old-owner", OLD).unwrap();

    // The stale writer keeps appending while its owner is still "alive".
    let mut child = Command::new("sh")
        .args([
            "-c",
            "while :; do printf '// stale\\n' >> app.rs; sleep 0.02; done",
        ])
        .current_dir(&repo.root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(120));

    let leases = LeaseRegistry::new();
    let lease = leases.register("app.rs", "old-owner", child.id());
    let blocked = leases.guard_handoff("app.rs");
    assert!(
        matches!(blocked, Err(LeaseError::OwnerAlive { .. })),
        "reassignment must wait until the old writer cannot write"
    );

    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!leases.alive("app.rs"));
    assert!(leases.guard_handoff("app.rs").is_ok());
    leases.revoke("app.rs", lease.token).unwrap();

    let successor = ws.handoff("app.rs", "new-owner", claim.generation).unwrap();
    assert_eq!(successor.generation, 1);
    assert_eq!(successor.owner, "new-owner");
    ws.edit("card-new", "app.rs", "new-owner", NEW).unwrap();

    let old_checkout = checkout(&repo, "m1-5-old");
    let new_checkout = checkout(&repo, "m1-5-new");
    assert_eq!(
        reconstruct(&ws, "card-old", &old_checkout).unwrap().len(),
        1
    );
    assert_eq!(
        reconstruct(&ws, "card-new", &new_checkout).unwrap().len(),
        1
    );
    let old_diff = git_diff(&old_checkout);
    let new_diff = git_diff(&new_checkout);

    assert!(old_diff.contains("OLD-CARD") && !old_diff.contains("NEW-CARD"));
    assert!(new_diff.contains("NEW-CARD") && !new_diff.contains("OLD-CARD"));
    assert!(!old_diff.contains("stale") && !new_diff.contains("stale"));

    let evidence = format!(
        "# M1.5 kill-owner handoff gate\n\n\
         Race result: handoff blocked while pid {} was alive ({:?}); \
         allowed after kill and wait. Claim generation {} -> {}.\n\n\
         ## Reconstructed card-old diff\n\n```diff\n{}```\n\n\
         ## Reconstructed card-new diff\n\n```diff\n{}```\n\n\
         ## Original human diff (config.rs)\n\n```diff\n{}```\n\n\
         No stale write appears in either reconstructed diff. The successor \
         started from a fresh read of the file after the old writer died.\n",
        lease.pid,
        blocked,
        claim.generation,
        successor.generation,
        old_diff,
        new_diff,
        repo.human_diff()
    );
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/evidence/M1.5-gate.md");
    std::fs::write(out, evidence).unwrap();

    repo.git_ok(&[
        "worktree",
        "remove",
        "--force",
        old_checkout.to_str().unwrap(),
    ]);
    repo.git_ok(&[
        "worktree",
        "remove",
        "--force",
        new_checkout.to_str().unwrap(),
    ]);
    std::fs::remove_dir_all(&old_checkout).ok();
    std::fs::remove_dir_all(&new_checkout).ok();
}
