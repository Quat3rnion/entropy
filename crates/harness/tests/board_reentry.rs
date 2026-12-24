use harness::board::Board;
use std::{sync::mpsc, thread, time::Duration};

#[test]
fn another_thread_can_read_after_the_writer_releases_the_board() {
    let board = std::sync::Arc::new(Board::open_in_memory().unwrap());
    let conn = board.conn_for_events().unwrap();
    let reader = board.clone();
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        tx.send(()).unwrap();
        reader.projects().unwrap()
    });
    rx.recv().unwrap();
    drop(conn);
    assert!(worker.join().unwrap().is_empty());
}

#[test]
fn nested_board_read_reports_the_held_guard_instead_of_hanging() {
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let board = Board::open_in_memory().unwrap();
        let other = Board::open_in_memory().unwrap();
        let conn = board.conn_for_events().unwrap();
        let error = board.card("missing").unwrap_err().to_string();
        assert!(other.projects().is_ok());
        drop(conn);
        assert!(board.projects().is_ok());
        tx.send(error).unwrap();
    });
    let error = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("board read hung");
    worker.join().unwrap();
    assert!(
        error.contains("drop") && error.contains("conn_for_events"),
        "{error}"
    );
}
