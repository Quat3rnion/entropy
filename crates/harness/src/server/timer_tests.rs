//! A panic in one pass of a timer thread does not end the thread.

use super::TimerThread;
use crate::controller::Controller;

fn controller(name: &str) -> Controller {
    Controller::open_fixture(&Controller::scratch(name), 1).unwrap()
}

#[test]
fn a_panicked_pass_is_reported_once_and_the_next_pass_runs() {
    let c = controller("timer-pass");
    let mut timer = TimerThread::new("automatic review");
    let mut passes = 0;
    for _ in 0..2 {
        timer.pass(&c, || panic!("injected sweep panic"));
    }
    timer.pass(&c, || passes += 1);
    assert_eq!(passes, 1);
    let notes: Vec<_> = c
        .notifications
        .list(false)
        .unwrap()
        .into_iter()
        .filter(|n| n.title == "Background sweep failed")
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].body.contains("automatic review"), "{notes:?}");
    assert!(notes[0].body.contains("injected sweep panic"), "{notes:?}");
}

#[test]
fn a_pass_that_panics_under_a_sweep_gate_does_not_block_the_next_pass() {
    let c = controller("timer-gates");
    let mut timer = TimerThread::new("publication");
    timer.pass(&c, || {
        let _publish = c.publish_gate.lock().unwrap();
        let _drain = c.queue_drain.lock().unwrap();
        let _feed = c.feed_sweep.lock().unwrap();
        let _spend = c.spend_gate.lock().unwrap();
        panic!("injected sweep panic");
    });
    c.sweep_publications(chrono::Utc::now()).unwrap();
    c.drain_provider_queues().unwrap();
    c.sweep_forge_feed(chrono::Utc::now()).unwrap();
    assert!(c.spend_gate.lock().is_ok());
}
