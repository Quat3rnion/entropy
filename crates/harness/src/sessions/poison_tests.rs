use super::*;

fn poison(run: impl FnOnce() + Send) {
    std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
}

#[test]
fn a_panic_under_the_store_lock_leaves_the_store_usable() {
    let registry = SqliteSessionRegistry::open_in_memory().unwrap();

    registry
        .lock()
        .unwrap()
        .execute_batch("CREATE TABLE poison_probe(x)")
        .unwrap();
    poison(|| {
        let mut conn = registry.lock().unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute("INSERT INTO poison_probe VALUES (1)", [])
            .unwrap();
        panic!("injected panic");
    });
    poison(|| {
        let _cancels = registry.cancel_tokens();
        panic!("injected panic");
    });
    let (session, _) = registry
        .create_session("agent", "project", "goal", "general", NewSession::Chat)
        .unwrap();
    assert!(registry.get(&session.id).unwrap().is_some());
    let first = registry.cancellation("absent");
    assert!(std::sync::Arc::ptr_eq(
        &first,
        &registry.cancellation("absent")
    ));
    let rows: i64 = registry
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}
