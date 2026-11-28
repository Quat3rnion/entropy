//! M1.3 acceptance: independent reconstruction of A and B from one dirty
//! tree, stale-base rejection, preserved human edit, and explicit ambiguity.

use harness::attribution::{reconstruct, AttributionError};
use harness::fixture::DisposableRepo;
use harness::types::ClaimError;
use harness::workspace::Workspace;
use std::path::PathBuf;
use uuid::Uuid;

const A_EDIT: &str = "pub fn add(a: i32, b: i32) -> i32 { a + b + 1 } // card A\n";
const B_EDIT: &str = "pub fn parse(s: &str) -> usize { s.len() + 2 } // card B\n";

fn clean_checkout(repo: &DisposableRepo, label: &str) -> PathBuf {
    let path = harness::types::scratch_root().join(format!("{label}-{}", Uuid::new_v4()));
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

fn diff(repo: &DisposableRepo, checkout: &PathBuf) -> String {
    let out = std::process::Command::new("git")
        .args(["diff", "--", "."])
        .current_dir(checkout)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = repo;
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn two_cards_reconstruct_independently_and_keep_the_human_edit() {
    let repo = DisposableRepo::new("m1-3-reconstruct");
    let ws = repo.workspace();
    let a = ws.claim("app.rs", "A").unwrap();
    let b = ws.claim("parser.rs", "B").unwrap();
    assert_eq!(a.generation, 0);
    assert_eq!(b.generation, 0);

    let da = ws.edit("card-A", "app.rs", "A", A_EDIT).unwrap();
    let db = ws.edit("card-B", "parser.rs", "B", B_EDIT).unwrap();
    assert_eq!(da.base_revision, a.base_revision);
    assert_eq!(db.base_revision, b.base_revision);

    let checkout_a = clean_checkout(&repo, "card-a");
    let checkout_b = clean_checkout(&repo, "card-b");
    assert_eq!(reconstruct(&ws, "card-A", &checkout_a).unwrap().len(), 1);
    assert_eq!(reconstruct(&ws, "card-B", &checkout_b).unwrap().len(), 1);

    let diff_a = diff(&repo, &checkout_a);
    let diff_b = diff(&repo, &checkout_b);
    assert!(diff_a.contains("card A"), "A diff must contain A's edit");
    assert!(
        !diff_a.contains("card B"),
        "A diff must not contain B's edit"
    );
    assert!(diff_b.contains("card B"), "B diff must contain B's edit");
    assert!(
        !diff_b.contains("card A"),
        "B diff must not contain A's edit"
    );
    assert!(diff_a.contains("maintainer") && diff_b.contains("maintainer"));

    repo.git_ok(&[
        "worktree",
        "remove",
        "--force",
        checkout_a.to_str().unwrap(),
    ]);
    repo.git_ok(&[
        "worktree",
        "remove",
        "--force",
        checkout_b.to_str().unwrap(),
    ]);
    std::fs::remove_dir_all(&checkout_a).ok();
    std::fs::remove_dir_all(&checkout_b).ok();
}

#[test]
fn stale_base_and_ambiguous_edits_are_reported() {
    let repo = DisposableRepo::new("m1-3-stale");
    let ws = repo.workspace();
    ws.claim("app.rs", "A").unwrap();
    let first = ws.edit("card-A", "app.rs", "A", A_EDIT).unwrap();
    assert_eq!(
        first.result_revision,
        harness::types::revision_of(A_EDIT.as_bytes())
    );

    let stale = ws.edit("card-A", "app.rs", "A", "second edit\n");
    assert!(matches!(
        stale,
        Err(AttributionError::Claim(ClaimError::StaleBase { .. }))
    ));

    let wrong_owner = ws.edit("card-A", "app.rs", "B", "other\n");
    assert!(matches!(
        wrong_owner,
        Err(AttributionError::Ambiguous { .. })
    ));

    // A second card cannot silently take over an already attributed file.
    let wrong_card = ws.edit("card-Z", "app.rs", "A", "third\n");
    assert!(matches!(
        wrong_card,
        Err(AttributionError::Ambiguous { .. })
    ));
}

#[test]
fn handoff_produces_a_fresh_base_for_the_successor() {
    let repo = DisposableRepo::new("m1-3-handoff");
    let ws = repo.workspace();
    let first = ws.claim("parser.rs", "A").unwrap();
    repo.write("parser.rs", B_EDIT);
    let second = ws.handoff("parser.rs", "B", first.generation).unwrap();
    let _ = &ws;
    assert_eq!(
        second.base_revision,
        harness::types::revision_of(B_EDIT.as_bytes())
    );

    let delta = ws.edit("card-B", "parser.rs", "B", B_EDIT).unwrap();
    assert_eq!(delta.base_revision, second.base_revision);
}
