//! A start beside another holder of the state directory lock.

use harness::controller::Controller;
use std::time::Duration;

fn skipped(c: &Controller) -> usize {
    c.notifications
        .list(false)
        .unwrap()
        .into_iter()
        .filter(|n| n.title == "Startup recovery was skipped")
        .count()
}

fn held_state(name: &str) -> (std::path::PathBuf, std::fs::File) {
    let dir = Controller::scratch(name);
    std::fs::create_dir_all(&dir).unwrap();
    let lock = std::fs::File::create(dir.join("controller.lock")).unwrap();
    lock.lock_shared().unwrap();
    (dir, lock)
}

#[test]
fn a_start_with_a_held_lock_warns_in_the_panel() {
    let (dir, _lock) = held_state("start-lock-held");
    let c = Controller::open_fixture(&dir, 1).unwrap();
    assert_eq!(skipped(&c), 1);
    drop(c);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_start_waits_for_a_lock_that_is_released_soon() {
    let (dir, lock) = held_state("start-lock-brief");
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        drop(lock);
    });
    let c = Controller::open_fixture(&dir, 1).unwrap();
    release.join().unwrap();
    assert_eq!(skipped(&c), 0);
    // The controller took the lock alone, and holds it shared now.
    let other = std::fs::File::options()
        .write(true)
        .open(dir.join("controller.lock"))
        .unwrap();
    other.try_lock_shared().unwrap();
    drop(c);
    std::fs::remove_dir_all(&dir).unwrap();
}
