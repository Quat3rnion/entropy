//! The message store waits for a slow writer, and a backup holds its log.

use harness::controller::Controller;
use harness::messaging::Messaging;
use std::time::Duration;

#[test]
fn a_send_waits_for_a_slow_writer() {
    let dir = Controller::scratch("messaging-slow");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("messaging.db");
    let messages = Messaging::open(&path).unwrap();
    messages.worker("p", "b").unwrap();
    let sender = messages.worker("p", "a").unwrap();
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(7));
        writer.execute_batch("COMMIT").unwrap();
    });
    sender.ask("b", "hello").unwrap();
    release.join().unwrap();
    drop(sender);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_backup_holds_the_write_ahead_log() {
    let dir = Controller::scratch("messaging-backup");
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let path = state.join("messaging.db");
    let messages = Messaging::open(&path).unwrap();
    messages.worker("p", "b").unwrap();
    messages
        .worker("p", "a")
        .unwrap()
        .ask("b", "in-the-log")
        .unwrap();
    // The connection stays open, so the message is only in the log.
    assert!(state.join("messaging.db-wal").metadata().unwrap().len() > 0);
    let script =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/backup-state.py");
    let status = std::process::Command::new("python3")
        .arg(&script)
        .arg("create")
        .args([&state, &dir.join("logs"), &dir.join("backups")])
        .arg("test")
        .status()
        .unwrap();
    assert!(status.success());
    let target = std::fs::read_to_string(dir.join("backups/latest")).unwrap();
    let copy = std::path::Path::new(target.trim()).join("state/messaging.db");
    assert!(!copy.with_extension("db-wal").exists());
    let copy = rusqlite::Connection::open(copy).unwrap();
    let count: i64 = copy
        .query_row(
            "SELECT count(*) FROM m4_messages WHERE payload LIKE '%in-the-log%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    drop(messages);
    std::fs::remove_dir_all(&dir).unwrap();
}
