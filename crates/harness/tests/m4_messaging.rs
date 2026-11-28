use harness::messaging::{Channel, Delivery, MessageKind, Messaging};
use harness::types::scratch_root;
use uuid::Uuid;

#[test]
fn restart_recovers_question_and_commits_only_one_correlated_reply() {
    let path = scratch_root().join(format!("m4-mail-{}.sqlite", Uuid::new_v4()));
    let mail = Messaging::open(&path).unwrap();
    let api = mail.worker("project", "api").unwrap();
    {
        let cli = mail.worker("project", "cli").unwrap();
        assert!(cli.unread(10).unwrap().is_empty());
    }
    let question = api.ask("cli", "Which contract are you using?").unwrap();
    drop(mail);
    let mail = Messaging::open(&path).unwrap();
    let cli = mail.worker("project", "cli").unwrap();
    let restarted = Messaging::open(&path).unwrap();
    let other_cli = restarted.worker("project", "cli").unwrap();
    assert_eq!(cli.unread(10).unwrap()[0].message.id, question);
    assert_eq!(other_cli.unread(10).unwrap()[0].message.id, question);
    let reply = cli
        .process(question, Delivery::Reply("Revision 2".into()))
        .unwrap()
        .unwrap();
    assert!(other_cli
        .process(question, Delivery::Reply("Duplicate".into()))
        .is_err());
    assert!(other_cli.unread(10).unwrap().is_empty());
    let received = restarted
        .worker("project", "api")
        .unwrap()
        .unread(10)
        .unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].message.id, reply);
    assert_eq!(received[0].message.kind, MessageKind::Reply { question });
    drop(restarted);
    drop(mail);
    let restored = Messaging::open(&path).unwrap();
    let cli = restored.worker("project", "cli").unwrap();
    assert!(cli.unread(10).unwrap().is_empty());
    assert!(cli
        .process(question, Delivery::Reply("Duplicate".into()))
        .is_err());
    drop(restored);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn channel_membership_project_scope_and_wake_limit_do_not_drop_mail() {
    let mail = Messaging::open_in_memory().unwrap();
    let api = mail.worker("p", "api").unwrap();
    let cli = mail.worker("p", "cli").unwrap();
    let other = mail.worker("p", "other").unwrap();
    let outsider = mail.worker("q", "cli").unwrap();
    let feature = Channel::Feature("card-1".into());
    for worker in [&api, &cli, &outsider] {
        worker.join(&feature).unwrap();
    }
    for worker in [&api, &other] {
        worker.join(&Channel::Project).unwrap();
    }
    let general = api.post(&Channel::Project, "General", &[]).unwrap();
    let quiet = api.post(&feature, "Notes", &[]).unwrap();
    assert!(api.post(&feature, "Wrong scope", &["other"]).is_err());
    for _ in 0..12 {
        api.post(&feature, "Handoff", &["cli"]).unwrap();
    }
    let messages = cli.unread(20).unwrap();
    assert_eq!(messages.len(), 13);
    assert_eq!(messages[0].message.id, quiet);
    assert!(!messages[0].wake);
    assert_eq!(messages[1].message.mentions, ["cli"]);
    assert_eq!(messages.iter().filter(|message| message.wake).count(), 10);
    for expected in &messages[1..=10] {
        assert_eq!(cli.take_wake().unwrap(), Some(expected.message.id));
    }
    assert_eq!(cli.take_wake().unwrap(), None);
    assert_eq!(cli.unread(20).unwrap().len(), 13);
    assert!(cli.process(messages[1].message.id, Delivery::Ack).is_err());
    assert!(cli
        .process(quiet, Delivery::Reply("Not a question".into()))
        .is_err());
    cli.process(quiet, Delivery::Ack).unwrap();
    assert_eq!(cli.unread(20).unwrap().len(), 12);
    assert_eq!(other.unread(20).unwrap()[0].message.id, general);
    assert!(outsider.unread(20).unwrap().is_empty());
}
