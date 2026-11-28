//! Scoped memory acceptance tests against separate SQLite connections.

use harness::memory::{MemoryError, MemoryScope, MemoryStore};
use harness::types::scratch_root;
use std::sync::{Arc, Barrier};
use uuid::Uuid;

#[test]
fn isolates_scope_and_history_across_restarts() {
    let path = scratch_root().join(format!("m6-memory-{}.db", Uuid::new_v4()));
    let store = MemoryStore::open(&path).unwrap();
    let a = store.view("A", "owner");
    let b = store.view("B", "owner");
    let private = b.remember_preference("b-card", "B private").unwrap();
    let fact = b.remember_fact("b-card", "B project fact").unwrap();
    let global = store
        .share_convention("operator:owner", "Shared style")
        .unwrap();
    let b_history = b.append_history("b-session", "B session line").unwrap();
    let a_history = a.append_history("a-session", "A session line").unwrap();
    a.remember_fact("a-card", "A project fact").unwrap();
    drop(store);

    let store = MemoryStore::open(&path).unwrap();
    let a = store.view("A", "owner");
    let b = store.view("B", "owner");
    assert_eq!(a.inspect(&private.id).unwrap(), None);
    assert_eq!(a.inspect(&fact.id).unwrap(), None);
    assert_eq!(
        a.inspect(&global.id).unwrap().unwrap().scope,
        MemoryScope::Global
    );
    assert_eq!(b.inspect(&private.id).unwrap().unwrap().source, "b-card");
    let peer = store.view("B", "peer");
    assert!(peer.inspect(&fact.id).unwrap().is_some());
    assert!(peer.inspect(&private.id).unwrap().is_none());
    assert_eq!(a.search_history("session line").unwrap(), [a_history]);
    assert_eq!(b.search_history("session line").unwrap().len(), 1);
    assert!(peer.search_history("session line").unwrap().is_empty());
    assert!(a.inspect_history(&b_history.id).unwrap().is_none());
    assert!(a
        .context()
        .unwrap()
        .iter()
        .all(|item| !item.text.contains("session line")));
    assert_eq!(a.context().unwrap().len(), 2);
    assert!(matches!(
        a.correct(&global.id, 1, "a-card", "cannot replace global"),
        Err(MemoryError::NotFound)
    ));
    assert!(matches!(
        a.forget(&private.id, private.revision),
        Err(MemoryError::NotFound)
    ));
    let corrected = store
        .correct_convention(&global.id, 1, "operator:owner", "New style")
        .unwrap();
    assert_eq!(a.inspect(&global.id).unwrap(), Some(corrected));
    assert!(matches!(
        store.correct_convention(&fact.id, 1, "operator:owner", "Do not promote"),
        Err(MemoryError::NotFound)
    ));
    store.forget_convention(&global.id, 2).unwrap();
    assert!(b.inspect(&global.id).unwrap().is_none());
    println!(
        "scope: B facts and B private preferences are absent from A; session search is separate"
    );
}

#[test]
fn compare_and_swap_between_connections_then_forget() {
    let path = scratch_root().join(format!("m6-conflict-{}.db", Uuid::new_v4()));
    let store = MemoryStore::open(&path).unwrap();
    let entry = store
        .view("A", "owner")
        .remember_fact("card", "Original")
        .unwrap();
    let start = Arc::new(Barrier::new(2));
    let results = std::thread::scope(|scope| {
        let run = |text| {
            let start = Arc::clone(&start);
            let path = &path;
            let id = &entry.id;
            scope.spawn(move || {
                let store = MemoryStore::open(path);
                start.wait();
                store?.view("A", "owner").correct(id, 1, text, text)
            })
        };
        let a = run("Correction A");
        let b = run("Correction B");
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(MemoryError::Conflict)))
            .count(),
        1
    );
    let winner = results.into_iter().find_map(Result::ok).unwrap();
    let view = store.view("A", "owner");
    assert_eq!(winner.revision, 2);
    assert_eq!(view.inspect(&entry.id).unwrap(), Some(winner));
    assert!(matches!(
        view.forget(&entry.id, 1),
        Err(MemoryError::Conflict)
    ));
    view.forget(&entry.id, 2).unwrap();
    let history = view
        .append_history("session", "Forget this history")
        .unwrap();
    let corrected = view.correct_history(&history.id, 1, "Redacted").unwrap();
    assert_eq!(corrected.revision, 2);
    assert_eq!(corrected.session, "session");
    assert!(matches!(
        view.forget_history(&history.id, 1),
        Err(MemoryError::Conflict)
    ));
    view.forget_history(&history.id, 2).unwrap();
    drop(store);
    let store = MemoryStore::open(&path).unwrap();
    let view = store.view("A", "owner");
    assert!(view.inspect(&entry.id).unwrap().is_none());
    assert!(view.context().unwrap().is_empty());
    assert!(view.search_history("").unwrap().is_empty());
    assert!(matches!(
        view.correct(&entry.id, 2, "stale", "No resurrection"),
        Err(MemoryError::NotFound)
    ));
    println!("conflict: one winner at revision 2 and one conflict; stale deletion refused");
    println!("deletion: fact and history absent after reopen; stale correction cannot resurrect the fact");
}
