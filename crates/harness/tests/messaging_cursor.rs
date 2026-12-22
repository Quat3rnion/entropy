//! The read cursor belongs to one worker, not to the first worker of a project.
use harness::messaging::{Delivery, Messaging, SettleReply};

/// "builder" sorts first and holds a higher cursor than "scout".
fn two_cursors() -> (Messaging, i64, i64) {
    let mail = Messaging::open_in_memory().unwrap();
    let builder = mail.worker("p", "builder").unwrap();
    let scout = mail.worker("p", "scout").unwrap();
    let zed = mail.worker("p", "zed").unwrap();
    let first = zed.ask("scout", "one").unwrap();
    let second = zed.ask("scout", "two").unwrap();
    let other = zed.ask("builder", "three").unwrap();
    builder.process(other, Delivery::Ack).unwrap();
    assert_eq!(scout.unread(10).unwrap().len(), 2);
    (mail, first, second)
}

fn unread_ids(mail: &Messaging, name: &str) -> Vec<i64> {
    let worker = mail.worker("p", name).unwrap();
    let unread = worker.unread(10).unwrap();
    unread.iter().map(|entry| entry.message.id).collect()
}

#[test]
fn a_settled_reply_does_not_skip_earlier_unread_mail() {
    let (mail, first, second) = two_cursors();
    mail.settle_reply(
        "p",
        "scout",
        second,
        "answer",
        SettleReply::Direct {
            recipients: &["zed"],
            card: None,
            session: None,
            channel: None,
        },
    )
    .unwrap();
    assert!(unread_ids(&mail, "scout").contains(&first));
}

#[test]
fn an_acknowledgement_does_not_skip_earlier_unread_mail() {
    let (mail, first, second) = two_cursors();
    mail.acknowledge("p", "scout", second).unwrap();
    assert!(unread_ids(&mail, "scout").contains(&first));
}

#[test]
fn a_lower_named_worker_with_no_cursor_does_not_hold_back_another() {
    let mail = Messaging::open_in_memory().unwrap();
    mail.worker("p", "admin").unwrap();
    let scout = mail.worker("p", "scout").unwrap();
    let zed = mail.worker("p", "zed").unwrap();
    let first = zed.ask("scout", "one").unwrap();
    let second = zed.ask("scout", "two").unwrap();
    scout.process(first, Delivery::Ack).unwrap();
    mail.acknowledge("p", "scout", second).unwrap();
    assert!(unread_ids(&mail, "scout").is_empty());
}
