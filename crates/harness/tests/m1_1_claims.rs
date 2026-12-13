//! M1.1 regression: a disposable fixture with two scripted workers, and a
//! failing test that exactly one worker may claim the same file at a time.

use harness::fixture::{DisposableRepo, ScriptedWorker};
use std::sync::Arc;
use std::thread;

#[test]
fn fixture_has_committed_baseline_and_uncommitted_maintainer_edit() {
    let repo = DisposableRepo::new("m1-1-fixture");
    assert!(!repo.head().is_empty(), "baseline commit must exist");
    assert!(
        repo.human_diff().contains("maintainer"),
        "maintainer edit must remain uncommitted in the shared tree"
    );
    let status = repo.git(&["status", "--porcelain", "--", "config.rs"]);
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("config.rs"), "maintainer edit must be dirty");
}

#[test]
fn same_file_concurrent_claims_allow_exactly_one_owner() {
    let repo = DisposableRepo::new("m1-1-race");
    let ws = Arc::new(repo.workspace());
    let a = Arc::new(ScriptedWorker::new(
        "A",
        "app.rs",
        "pub fn add(a: i32, b: i32) -> i32 { a + b + 1 } // A\n",
    ));
    let b = Arc::new(ScriptedWorker::new(
        "B",
        "app.rs",
        "pub fn add(a: i32, b: i32) -> i32 { a + b + 2 } // B\n",
    ));

    let ws_a = Arc::clone(&ws);
    let ws_b = Arc::clone(&ws);
    let thread_a = thread::spawn(move || a.run(&ws_a));
    let thread_b = thread::spawn(move || b.run(&ws_b));
    let result_a = thread_a.join().expect("thread A");
    let result_b = thread_b.join().expect("thread B");

    let successes = [result_a.is_ok(), result_b.is_ok()]
        .iter()
        .filter(|&&ok| ok)
        .count();
    assert_eq!(
        successes, 1,
        "A and B requested the same file concurrently; exactly one may change it (A={:?}, B={:?})",
        result_a, result_b
    );
}

#[test]
fn distinct_files_can_be_claimed_concurrently() {
    let repo = DisposableRepo::new("m1-1-distinct");
    let ws = Arc::new(repo.workspace());
    let a = Arc::new(ScriptedWorker::new(
        "A",
        "app.rs",
        "pub fn add(a: i32, b: i32) -> i32 { a + b + 1 } // A\n",
    ));
    let b = Arc::new(ScriptedWorker::new(
        "B",
        "parser.rs",
        "pub fn parse(s: &str) -> usize { s.len() + 1 } // B\n",
    ));

    let ws_a = Arc::clone(&ws);
    let ws_b = Arc::clone(&ws);
    let thread_a = thread::spawn(move || a.run(&ws_a));
    let thread_b = thread::spawn(move || b.run(&ws_b));
    assert!(thread_a.join().unwrap().is_ok());
    assert!(thread_b.join().unwrap().is_ok());
    assert_eq!(ws.claims().unwrap().len(), 2);
}
