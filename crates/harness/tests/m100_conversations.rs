//! Conversations: durable wake outbox, channel membership, reactions and hub.
use harness::messaging::{Channel, Messaging};
use harness::types::scratch_root;
use rusqlite::Connection;
use std::path::Path;
use uuid::Uuid;

fn temp_mail() -> (Messaging, std::path::PathBuf) {
    let path = scratch_root().join(format!("m100-{}.sqlite", Uuid::new_v4()));
    (Messaging::open(&path).unwrap(), path)
}

/// (message_id, project, recipient, sender_kind, causal_depth, wake)
fn outbox_rows(path: &Path) -> Vec<(i64, String, String, String, i64, i64)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT message_id, project, recipient, sender_kind, causal_depth, wake
             FROM message_outbox ORDER BY message_id, recipient",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .unwrap();
    rows.map(|row| row.unwrap()).collect()
}

#[test]
fn only_addressed_recipients_get_wake_rows_and_mentions_are_validated() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let carol = mail.worker("p", "carol").unwrap();
    let channel = Channel::Named("standup".into());
    for worker in [&alice, &bob, &carol] {
        worker.join(&channel).unwrap();
    }
    // A mention of a non-member is refused: mentions are structured routing.
    assert!(alice.post(&channel, "hi", &["carol", "dave"]).is_err());
    let id = alice.post(&channel, "standup", &["bob"]).unwrap();
    let rows = outbox_rows(&path);
    // Only the two non-sender members get rows; bob is mentioned (wake), carol is not.
    assert_eq!(rows.len(), 2, "{rows:?}");
    let bob_row = rows.iter().find(|row| row.2 == "bob").unwrap();
    let carol_row = rows.iter().find(|row| row.2 == "carol").unwrap();
    assert_eq!(
        *bob_row,
        (id, "p".into(), "bob".into(), "agent".into(), 0, 1)
    );
    assert_eq!(carol_row.5, 0, "non-mentioned member must not wake");
    assert_eq!(carol_row.3, "agent", "sender kind comes from the call path");
    // The wake row is the only pending wake; carol's row is inbox-only.
    let wakes = mail.pending_wakes(10).unwrap();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].recipient, "bob");
    assert_eq!(wakes[0].message_id, id);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn outbox_dedupes_per_recipient_and_dispatch_is_claimed_once() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    mail.worker("p", "bob").unwrap();
    let channel = Channel::Named("ops".into());
    alice.join(&channel).unwrap();
    mail.worker("p", "bob").unwrap().join(&channel).unwrap();
    let first = alice.post(&channel, "handoff", &["bob"]).unwrap();
    let before = outbox_rows(&path).len();
    // Replaying the same (message, project, recipient) row is a no-op: the
    // primary key dedupes, so a wake can never be queued twice.
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO message_outbox
               (message_id, project, recipient, sender_kind, causal_depth, wake, created_at)
             VALUES (?1, 'p', 'bob', 'agent', 0, 1, '2026-01-01T00:00:00Z')",
            rusqlite::params![first],
        )
        .unwrap();
    }
    assert_eq!(outbox_rows(&path).len(), before, "primary key must dedupe");
    // Claim the wake once; a second claim must not hand it off again.
    mail.mark_dispatched(first, "p", "bob").unwrap();
    mail.mark_dispatched(first, "p", "bob").unwrap();
    assert!(mail.pending_wakes(10).unwrap().is_empty());
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn reply_depth_grows_and_operator_sends_are_exempt_from_agent_kind() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let question = alice.ask("bob", "Need your read").unwrap();
    let rows = outbox_rows(&path);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].4, 0, "a fresh question is depth zero");
    assert_eq!(rows[0].3, "agent");
    // bob replies; the reply to the question is depth one and wakes alice.
    let reply = bob
        .process(
            question,
            harness::messaging::Delivery::Reply("Here is my read.".into()),
        )
        .unwrap()
        .unwrap();
    let rows = outbox_rows(&path);
    let reply_row = rows.iter().find(|row| row.0 == reply).unwrap();
    assert_eq!(reply_row.4, 1, "a reply grows the causal depth by one");
    assert_eq!(reply_row.5, 1, "a reply is addressed to its asker");
    // An operator broadcast records the operator kind at depth zero and wakes.
    mail.broadcast("operator", "p", "standup", "ops note", &["bob"])
        .unwrap();
    let rows = outbox_rows(&path);
    let operator_row = rows.iter().find(|row| row.3 == "operator").unwrap();
    assert_eq!(operator_row.4, 0, "operator sends start at depth zero");
    assert_eq!(operator_row.5, 1, "a broadcast recipient is addressed");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn channel_post_without_mentions_wakes_nobody_and_membership_is_required() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let outsider = mail.worker("p", "outsider").unwrap();
    let channel = Channel::Named("design".into());
    alice.join(&channel).unwrap();
    bob.join(&channel).unwrap();
    // Membership is required: a non-member cannot post, and nothing joins them.
    assert!(outsider.post(&channel, "hi", &[]).is_err());
    // A post without mentions wakes nobody.
    let id = alice.post(&channel, "FYI only", &[]).unwrap();
    assert!(mail.pending_wakes(10).unwrap().is_empty());
    let rows = outbox_rows(&path);
    assert_eq!(rows.len(), 1, "only the other member gets a row");
    assert_eq!(rows[0].5, 0, "no mention means no wake");
    // The unread count is real: delivered to bob's inbox, gone once read.
    assert_eq!(
        mail.channel_unread("p", "named:design", Some("bob"))
            .unwrap(),
        1
    );
    // The DM badge counts direct messages only: a channel post never lights it.
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 0);
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO message_reads (id, worker, read_at) VALUES (?1, 'bob', ?2)",
            rusqlite::params![id, "2026-01-01T00:00:00Z"],
        )
        .unwrap();
    }
    assert_eq!(
        mail.channel_unread("p", "named:design", Some("bob"))
            .unwrap(),
        0
    );
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 0);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn agent_unread_counts_direct_messages_only() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 0);
    let question = alice.ask("bob", "need your read").unwrap();
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 1);
    // Acknowledging a DM delivery removes it from the badge.
    bob.process(question, harness::messaging::Delivery::Ack)
        .unwrap();
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 0);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn named_channels_cannot_alias_feature_channel_memberships() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let card = Channel::Feature("t_card".into());
    let namesake = Channel::Named("t_card".into());
    alice.join(&card).unwrap();
    bob.join(&namesake).unwrap();
    // The namesake membership is separate: bob is not a member of the
    // feature channel, so a post there cannot address him.
    assert!(alice.post(&card, "hi", &["bob"]).is_err());
    assert_eq!(mail.channel_members("p", "t_card").unwrap(), ["bob"]);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn reaction_requires_a_message_in_the_callers_project() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    mail.worker("p", "bob").unwrap();
    let id = alice.ask("bob", "review?").unwrap();
    // The message lives in project p: reacting as project q must be refused.
    assert!(mail.react("q", id, "alice", "thumbsup").is_err());
    assert!(mail.react("p", id, "alice", "thumbsup").is_ok());
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn mention_only_channel_reply_reaches_every_member_and_wakes_only_the_author() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let carol = mail.worker("p", "carol").unwrap();
    let channel = Channel::Named("design".into());
    for worker in [&alice, &bob, &carol] {
        worker.join(&channel).unwrap();
    }
    let root = alice.post(&channel, "plan", &["bob"]).unwrap();
    // Bob answers in the channel: the reply keeps the channel, reaches carol
    // inbox-only, and wakes only the author he replies to.
    let reply = mail
        .reply_in_channel(
            "p",
            "bob",
            harness::messaging::SenderKind::Agent,
            &["alice"],
            "agreed",
            root,
        )
        .unwrap();
    // Carol receives the root post and the reply: both are delivered to the
    // channel, and only the reply's author wakes.
    assert_eq!(
        mail.channel_unread("p", "named:design", Some("carol"))
            .unwrap(),
        2
    );
    let wakes = mail.pending_wakes(10).unwrap();
    let reply_wakes: Vec<_> = wakes
        .iter()
        .filter(|wake| wake.message_id == reply)
        .collect();
    assert_eq!(reply_wakes.len(), 1);
    assert_eq!(reply_wakes[0].recipient, "alice");
    // Carol's inbox row is delivered but never wakes her.
    let rows = outbox_rows(&path);
    let carol_row = rows
        .iter()
        .find(|row| row.0 == reply && row.2 == "carol")
        .unwrap();
    assert_eq!(carol_row.5, 0, "an unmentioned member must not wake");
    // A non-member cannot answer into the channel.
    let outsider = mail.worker("p", "outsider").unwrap();
    assert!(mail
        .reply_in_channel(
            "p",
            "outsider",
            harness::messaging::SenderKind::Agent,
            &["alice"],
            "me too",
            root
        )
        .is_err());
    let _ = outsider;
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn acknowledge_consumes_a_delivery_exactly_once() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let first = alice.ask("bob", "one").unwrap();
    let second = alice.ask("bob", "two").unwrap();
    // Acknowledging a message that is not next records the read without
    // skipping the earlier unread delivery.
    mail.acknowledge("p", "bob", second).unwrap();
    let peeked = bob.unread(10).unwrap();
    assert_eq!(peeked.len(), 2);
    assert_eq!(peeked[0].message.id, first);
    assert!(bob
        .process(second, harness::messaging::Delivery::Ack)
        .is_err());
    // Acknowledging the next delivery consumes it: it is no longer next, so
    // it can never be processed a second time.
    mail.acknowledge("p", "bob", first).unwrap();
    assert!(bob
        .process(first, harness::messaging::Delivery::Ack)
        .is_err());
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 0);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn settle_reply_commits_reply_and_consumption_together_and_never_repeats() {
    use harness::messaging::SettleReply;
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let question = alice.ask("bob", "need your read").unwrap();
    // Ordering A: settle first. The reply and the consumption commit together.
    let reply = mail
        .settle_reply(
            "p",
            "bob",
            question,
            "here is my read",
            SettleReply::Direct {
                recipients: &["alice"],
                card: None,
                session: None,
                channel: None,
            },
        )
        .unwrap();
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 0);
    // A settled delivery is never processed again: no second answer.
    assert!(bob
        .process(question, harness::messaging::Delivery::Ack)
        .is_err());
    // Ordering B: process first; settle then refuses.
    let other = alice.ask("bob", "second").unwrap();
    bob.process(other, harness::messaging::Delivery::Ack)
        .unwrap();
    assert!(mail
        .settle_reply(
            "p",
            "bob",
            other,
            "too late",
            SettleReply::Direct {
                recipients: &["alice"],
                card: None,
                session: None,
                channel: None,
            },
        )
        .is_err());
    // A failed settle writes nothing: the message stays unread and processable.
    let third = alice.ask("bob", "third").unwrap();
    assert!(mail
        .settle_reply(
            "p",
            "bob",
            third,
            " ",
            SettleReply::Direct {
                recipients: &["alice"],
                card: None,
                session: None,
                channel: None,
            },
        )
        .is_err());
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 1);
    bob.process(third, harness::messaging::Delivery::Ack)
        .unwrap();
    let conn = Connection::open(&path).unwrap();
    let replies: i64 = conn
        .query_row(
            "SELECT count(*) FROM m4_messages WHERE payload LIKE '%\"Reply\"%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(replies, 1, "only the first settle produced a reply");
    let _ = reply;
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn settle_handles_out_of_order_and_concurrent_races_once() {
    use harness::messaging::SettleReply;
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let first = alice.ask("bob", "one").unwrap();
    let second = alice.ask("bob", "two").unwrap();
    // Out of order: settling the later message keeps the earlier one next.
    mail.settle_reply(
        "p",
        "bob",
        second,
        "two",
        SettleReply::Direct {
            recipients: &["alice"],
            card: None,
            session: None,
            channel: None,
        },
    )
    .unwrap();
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 1);
    let peeked = bob.unread(10).unwrap();
    assert_eq!(peeked[0].message.id, first);
    bob.process(first, harness::messaging::Delivery::Ack)
        .unwrap();
    // The settled message is refused by both consumption paths.
    assert!(bob
        .process(second, harness::messaging::Delivery::Ack)
        .is_err());
    assert!(mail
        .settle_reply(
            "p",
            "bob",
            second,
            "again",
            SettleReply::Direct {
                recipients: &["alice"],
                card: None,
                session: None,
                channel: None,
            },
        )
        .is_err());
    // A settled row beyond the cursor must not block the next ordinary delivery.
    let next = alice.ask("bob", "ordinary").unwrap();
    assert_eq!(bob.unread(1).unwrap()[0].message.id, next);
    bob.process(next, harness::messaging::Delivery::Ack)
        .unwrap();
    assert!(bob.unread(10).unwrap().is_empty());
    // Concurrency: two racers settle the same delivery, exactly one wins.
    let third = alice.ask("bob", "three").unwrap();
    let mail = std::sync::Arc::new(mail);
    let racers: Vec<_> = ["race a", "race b"]
        .into_iter()
        .map(|text| {
            let mail = std::sync::Arc::clone(&mail);
            std::thread::spawn(move || {
                mail.settle_reply(
                    "p",
                    "bob",
                    third,
                    text,
                    SettleReply::Direct {
                        recipients: &["alice"],
                        card: None,
                        session: None,
                        channel: None,
                    },
                )
            })
        })
        .collect();
    let mut wins = 0;
    for racer in racers {
        if racer.join().unwrap().is_ok() {
            wins += 1;
        }
    }
    assert_eq!(wins, 1, "exactly one racer may settle the delivery");
    let conn = Connection::open(&path).unwrap();
    let replies: i64 = conn
        .query_row(
            "SELECT count(*) FROM m4_messages WHERE payload LIKE '%\"Reply\"%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(replies, 2, "second and third each replied exactly once");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn channel_settle_fans_out_without_implicit_mentions_and_keeps_dm_links() {
    use harness::messaging::SettleReply;
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let carol = mail.worker("p", "carol").unwrap();
    let channel = Channel::Named("design".into());
    for worker in [&alice, &bob, &carol] {
        worker.join(&channel).unwrap();
    }
    let root = alice.post(&channel, "plan", &[]).unwrap();
    // Bob answers inside the channel: every member receives the reply and
    // nobody wakes, not even the author he replies to.
    let reply = mail
        .settle_reply(
            "p",
            "bob",
            root,
            "agreed",
            SettleReply::Channel {
                card: None,
                session: None,
            },
        )
        .unwrap();
    assert_eq!(
        mail.channel_unread("p", "named:design", Some("carol"))
            .unwrap(),
        2
    );
    assert_eq!(
        mail.channel_unread("p", "named:design", Some("alice"))
            .unwrap(),
        1
    );
    assert!(mail.pending_wakes(10).unwrap().is_empty());
    assert_eq!(mail.agent_unread("p", "alice").unwrap(), 0);
    // A direct settled reply keeps its work links and wakes its recipient.
    let question = alice.ask("bob", "need your read").unwrap();
    let dm = mail
        .settle_reply(
            "p",
            "bob",
            question,
            "here it is",
            SettleReply::Direct {
                recipients: &["alice"],
                card: Some("t_linked"),
                session: None,
                channel: None,
            },
        )
        .unwrap();
    let wakes = mail.pending_wakes(10).unwrap();
    // The channel fanout woke nobody: the only wakes are the original
    // question to bob and the DM reply to alice.
    let mut pairs: Vec<(i64, String)> = wakes
        .iter()
        .map(|wake| (wake.message_id, wake.recipient.clone()))
        .collect();
    pairs.sort();
    assert_eq!(
        pairs,
        vec![(question, "bob".to_string()), (dm, "alice".to_string())]
    );
    {
        let conn = Connection::open(&path).unwrap();
        let card: Option<String> = conn
            .query_row(
                "SELECT card FROM message_scope WHERE id = ?1",
                rusqlite::params![dm],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(card.as_deref(), Some("t_linked"), "the DM link is kept");
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn channel_membership_and_reactions_are_durable_and_scoped() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    mail.worker("p", "bob").unwrap();
    mail.create_channel("p", "design").unwrap();
    mail.create_channel("p", "design").unwrap(); // idempotent
    mail.add_channel_member("p", "design", "alice").unwrap();
    mail.add_channel_member("p", "design", "bob").unwrap();
    assert_eq!(
        mail.channel_members("p", "design").unwrap(),
        ["alice", "bob"]
    );
    assert!(mail
        .list_channels("p")
        .unwrap()
        .contains(&"design".to_string()));
    mail.remove_channel_member("p", "design", "bob").unwrap();
    assert_eq!(mail.channel_members("p", "design").unwrap(), ["alice"]);
    // Membership is project-scoped: another project does not see it.
    assert!(mail.channel_members("q", "design").unwrap().is_empty());

    // Reactions toggle and are scoped to the message.
    let id = alice.ask("bob", "review?").unwrap();
    let summary = mail.react("p", id, "alice", "thumbsup").unwrap();
    assert_eq!((summary.count, summary.mine), (1, true));
    // A different viewer sees the reaction but not as mine.
    let listed = mail.reactions("p", id, Some("bob")).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].emoji, "thumbsup");
    assert_eq!(listed[0].count, 1);
    assert!(!listed[0].mine);
    // Toggling again removes the reaction.
    let removed = mail.react("p", id, "alice", "thumbsup").unwrap();
    assert_eq!(removed.count, 0);
    assert!(mail.reactions("p", id, Some("alice")).unwrap().is_empty());
    std::fs::remove_file(&path).unwrap();
}

/// Seed a genuine legacy database: pre-namespacing tables and worker rows
/// only, so the first store open runs the one-time migration.
fn seed_legacy_db(path: &Path, workers: &[(&str, &str)]) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE m4_workers (
             project TEXT NOT NULL, name TEXT NOT NULL, cursor INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY (project, name)
         );
         CREATE TABLE m4_memberships (
             project TEXT NOT NULL, channel TEXT NOT NULL, worker TEXT NOT NULL,
             PRIMARY KEY (project, channel, worker)
         );
         CREATE TABLE m4_messages (id INTEGER PRIMARY KEY, payload TEXT NOT NULL);
         CREATE TABLE m4_broadcasts (
             dedupe_key TEXT PRIMARY KEY, message_id INTEGER NOT NULL,
             sender TEXT NOT NULL, project TEXT NOT NULL,
             channel TEXT NOT NULL, created_at TEXT NOT NULL
         );
         CREATE TABLE message_scope (
             id INTEGER PRIMARY KEY, project TEXT NOT NULL, card TEXT, session TEXT,
             channel TEXT, created_at TEXT
         );",
    )
    .unwrap();
    for (project, name) in workers {
        conn.execute(
            "INSERT OR IGNORE INTO m4_workers (project, name) VALUES (?1, ?2)",
            rusqlite::params![project, name],
        )
        .unwrap();
    }
}

/// A reply message seeded directly, the way a settled channel reply is stored.
fn insert_reply(path: &Path, project: &str, sender: &str, parent: i64, id: i64) -> i64 {
    let conn = Connection::open(path).unwrap();
    let payload = format!(
        r#"{{"id":0,"sender":"{sender}","kind":{{"Reply":{{"question":{parent}}}}},"body":"nested","mentions":[]}}"#
    );
    conn.execute(
        "INSERT INTO m4_messages(id, payload) VALUES (?1, ?2)",
        rusqlite::params![id, payload],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message_scope (id, project, card, session, channel, created_at)
         VALUES (?1, ?2, NULL, NULL, 'design', '2026-01-01T00:00:00Z')",
        rusqlite::params![id, project],
    )
    .unwrap();
    id
}

#[test]
fn legacy_memberships_migrate_to_namespaced_keys_without_aliasing() {
    let path = scratch_root().join(format!("m100-legacy-{}.sqlite", Uuid::new_v4()));
    {
        seed_legacy_db(&path, &[("p", "alice"), ("p", "bob"), ("p", "carol")]);
        // Real HEAD shapes, written with the raw-channel schema: a feature
        // post, a broadcast, and a join before any post.
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO message_scope (id, project, card, session, channel, created_at)
             VALUES (900, 'p', 't_legacy', NULL, 't_legacy', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        // HEAD broadcasts stored the broadcast name in message_scope.card and
        // recorded the broadcast itself in m4_broadcasts.
        conn.execute(
            "INSERT INTO message_scope (id, project, card, session, channel, created_at)
             VALUES (901, 'p', 'standup', NULL, 'standup', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_broadcasts (dedupe_key, message_id, sender, project, channel, created_at)
             VALUES ('k1', 901, 'operator', 'p', 'standup', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker)
             VALUES ('p', 't_legacy', 'alice')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker)
             VALUES ('p', 'standup', 'bob')",
            [],
        )
        .unwrap();
        // A join before any post leaves no scope or broadcast evidence.
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker)
             VALUES ('p', 't_prejoined', 'carol')",
            [],
        )
        .unwrap();
        drop(conn);
    }
    // Reopening runs the migration.
    let mail = Messaging::open(&path).unwrap();
    assert_eq!(
        mail.channel_members_of("p", "card:t_legacy").unwrap(),
        ["alice"]
    );
    // Broadcast evidence wins over the scope card: new broadcasts are named.
    assert_eq!(
        mail.channel_members_of("p", "named:standup").unwrap(),
        ["bob"]
    );
    // A join before any post is still a card membership at HEAD.
    assert_eq!(
        mail.channel_members_of("p", "card:t_prejoined").unwrap(),
        ["carol"]
    );
    // No aliasing: the namesake named room is a different, empty room.
    assert!(mail
        .channel_members_of("p", "named:t_legacy")
        .unwrap()
        .is_empty());
    let listings = mail.channel_listings("p").unwrap();
    let keys: Vec<&str> = listings
        .iter()
        .map(|listing| listing.key.as_str())
        .collect();
    assert!(keys.contains(&"card:t_legacy"), "{keys:?}");
    assert!(keys.contains(&"named:standup"), "{keys:?}");
    assert!(keys.contains(&"card:t_prejoined"), "{keys:?}");
    drop(mail);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn deep_threads_are_rejected_not_silently_demoted_to_dms() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let channel = Channel::Named("design".into());
    alice.join(&channel).unwrap();
    bob.join(&channel).unwrap();
    let root = alice.post(&channel, "plan", &[]).unwrap();
    // 64 nested replies resolve to their room.
    let mut current = root;
    for id in 901..=964 {
        current = insert_reply(&path, "p", "bob", current, id);
    }
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO m4_inbox (project, worker, id)
             VALUES ('p', 'bob', ?1)",
            rusqlite::params![current],
        )
        .unwrap();
    }
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 0);
    // The 65th hop is unsupported. A malformed legacy row must not break
    // unrelated reads, and must not leak onto the DM timeline.
    let deeper = insert_reply(&path, "p", "bob", current, 965);
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO m4_inbox (project, worker, id)
             VALUES ('p', 'bob', ?1)",
            rusqlite::params![deeper],
        )
        .unwrap();
    }
    assert_eq!(
        mail.agent_unread("p", "bob").unwrap(),
        0,
        "an unresolvable deep row is skipped, never counted as a DM"
    );
    assert_eq!(
        mail.channel_unread("p", "named:design", Some("bob"))
            .unwrap(),
        2,
        "only the resolvable rows light the badge; the unresolvable row adds nothing"
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn replies_are_depth_rejected_before_anything_is_written() {
    use harness::messaging::SettleReply;
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let channel = Channel::Named("design".into());
    alice.join(&channel).unwrap();
    bob.join(&channel).unwrap();
    let root = alice.post(&channel, "plan", &[]).unwrap();
    // Build the chain to depth 63: one more hop fits, two do not.
    let mut current = root;
    for id in 901..=963 {
        current = insert_reply(&path, "p", "bob", current, id);
    }
    // A depth-64 row written by hand (the guard only protects new writes).
    let one_too_deep = insert_reply(&path, "p", "bob", current, 964);
    for id in [current, one_too_deep] {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO m4_inbox (project, worker, id)
             VALUES ('p', 'bob', ?1)",
            rusqlite::params![id],
        )
        .unwrap();
    }
    // A reply to the depth-63 parent fits and is accepted.
    mail.reply_in_channel(
        "p",
        "bob",
        harness::messaging::SenderKind::Agent,
        &[],
        "fits",
        current,
    )
    .unwrap();
    // A reply to the depth-64 parent would create depth 65: refused.
    assert!(mail
        .reply_in_channel(
            "p",
            "bob",
            harness::messaging::SenderKind::Agent,
            &[],
            "too deep",
            one_too_deep,
        )
        .is_err());
    // Settlement refuses the over-deep parent on both branches.
    assert!(mail
        .settle_reply(
            "p",
            "bob",
            one_too_deep,
            "no",
            SettleReply::Channel {
                card: None,
                session: None,
            },
        )
        .is_err());
    assert!(mail
        .settle_reply(
            "p",
            "bob",
            one_too_deep,
            "no",
            SettleReply::Direct {
                recipients: &["alice"],
                card: None,
                session: None,
                channel: None,
            },
        )
        .is_err());
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn reply_destination_validation_is_project_scoped() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let channel = Channel::Named("alpha".into());
    alice.join(&channel).unwrap();
    bob.join(&channel).unwrap();
    let root = alice.post(&channel, "root", &[]).unwrap();
    let dm = alice.ask("bob", "question").unwrap();
    // A channel-rooted reply may not be answered into a different room...
    assert!(mail
        .validate_reply_room("p", root, Some("named:beta"))
        .is_err());
    // Only the original room is allowed, never a DM.
    assert!(mail
        .validate_reply_room("p", root, Some("named:alpha"))
        .is_ok());
    assert!(mail.validate_reply_room("p", root, None).is_err());
    // A DM-rooted reply accepts only an unscoped destination.
    assert!(mail.validate_reply_room("p", dm, None).is_ok());
    assert!(mail
        .validate_reply_room("p", dm, Some("named:alpha"))
        .is_err());
    // Another project's message is a scope refusal.
    assert!(mail.validate_reply_room("q", root, None).is_err());
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn nested_channel_replies_stay_out_of_the_dm_badge() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let channel = Channel::Named("design".into());
    alice.join(&channel).unwrap();
    bob.join(&channel).unwrap();
    let root = alice.post(&channel, "plan", &[]).unwrap();
    // A reply to a channel reply: the room is still the channel, so the DM
    // badge must not count it.
    let nested = insert_reply(&path, "p", "bob", root, 901);
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO m4_inbox (project, worker, id) VALUES ('p', 'bob', ?1)",
            rusqlite::params![nested],
        )
        .unwrap();
    }
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 0);
    // Clear the channel queue in order before the DM insertion: the nested
    // row is not next while the root post is still unread.
    bob.process(root, harness::messaging::Delivery::Ack)
        .unwrap();
    bob.process(nested, harness::messaging::Delivery::Ack)
        .unwrap();
    // A real direct message still counts.
    let question = alice.ask("bob", "dm").unwrap();
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 1);
    bob.process(question, harness::messaging::Delivery::Ack)
        .unwrap();
    assert_eq!(mail.agent_unread("p", "bob").unwrap(), 0);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn channel_settle_resolves_nested_replies_to_their_room() {
    use harness::messaging::SettleReply;
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let bob = mail.worker("p", "bob").unwrap();
    let carol = mail.worker("p", "carol").unwrap();
    let channel = Channel::Named("design".into());
    for worker in [&alice, &bob, &carol] {
        worker.join(&channel).unwrap();
    }
    let root = alice.post(&channel, "plan", &[]).unwrap();
    let nested = insert_reply(&path, "p", "carol", root, 901);
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO m4_inbox (project, worker, id) VALUES ('p', 'carol', ?1)",
            rusqlite::params![nested],
        )
        .unwrap();
    }
    // Carol's nested reply settles as a channel message: members receive it
    // and nobody wakes.
    let reply = mail
        .settle_reply(
            "p",
            "carol",
            nested,
            "agreed",
            SettleReply::Channel {
                card: None,
                session: None,
            },
        )
        .unwrap();
    // Senders never get an inbox row of their own: alice (reply recipient,
    // root author) sees only the reply; carol (nested author) sees only the
    // root post.
    assert_eq!(
        mail.channel_unread("p", "named:design", Some("alice"))
            .unwrap(),
        1
    );
    assert_eq!(
        mail.channel_unread("p", "named:design", Some("carol"))
            .unwrap(),
        1
    );
    assert!(mail.pending_wakes(10).unwrap().is_empty());
    assert!(reply > 0);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn channel_unread_separates_rooms_sharing_a_display_name() {
    let (mail, path) = temp_mail();
    let alice = mail.worker("p", "alice").unwrap();
    let op = mail.worker("p", "operator").unwrap();
    let named = Channel::Named("dup".into());
    let card = Channel::Feature("dup".into());
    for worker in [&alice, &op] {
        worker.join(&named).unwrap();
        worker.join(&card).unwrap();
    }
    // Alice posts once into each same-name room; the operator watches both.
    let worker = mail.worker("p", "alice").unwrap();
    let named_id = worker.post(&named, "note", &[]).unwrap();
    let card_id = worker.post(&card, "note", &[]).unwrap();
    assert_eq!(
        mail.channel_unread("p", "named:dup", Some("operator"))
            .unwrap(),
        1
    );
    assert_eq!(
        mail.channel_unread("p", "card:dup", Some("operator"))
            .unwrap(),
        1
    );
    // Reading one room leaves the other untouched.
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO message_reads (id, worker, read_at)
             VALUES (?1, 'operator', '2026-01-01T00:00:00Z')",
            rusqlite::params![named_id],
        )
        .unwrap();
    }
    assert_eq!(
        mail.channel_unread("p", "named:dup", Some("operator"))
            .unwrap(),
        0
    );
    assert_eq!(
        mail.channel_unread("p", "card:dup", Some("operator"))
            .unwrap(),
        1
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn prefixed_legacy_broadcast_memberships_migrate_once_and_stay_project_local() {
    let path = scratch_root().join(format!("m100-prefixed-{}.sqlite", Uuid::new_v4()));
    {
        seed_legacy_db(
            &path,
            &[("p", "alice"), ("p", "bob"), ("p", "carol"), ("q", "carol")],
        );
        let conn = Connection::open(&path).unwrap();
        // HEAD broadcast rooms whose names start with a reserved prefix:
        // raw keys 'card:standup' and 'named:briefing', each with its
        // broadcast evidence row.
        conn.execute(
            "INSERT INTO message_scope (id, project, card, session, channel, created_at)
             VALUES (900, 'p', 'card:standup', NULL, 'card:standup', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_broadcasts (dedupe_key, message_id, sender, project, channel, created_at)
             VALUES ('k1', 900, 'operator', 'p', 'card:standup', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_scope (id, project, card, session, channel, created_at)
             VALUES (901, 'p', 'named:briefing', NULL, 'named:briefing', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_broadcasts (dedupe_key, message_id, sender, project, channel, created_at)
             VALUES ('k2', 901, 'operator', 'p', 'named:briefing', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker) VALUES ('p', 'card:standup', 'alice')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker) VALUES ('p', 'named:briefing', 'bob')",
            [],
        )
        .unwrap();
        // Fresh typed rooms and a project without evidence stay untouched.
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker) VALUES ('p', 'named:design', 'carol')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker) VALUES ('p', 'card:t_abc', 'alice')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker) VALUES ('q', 'card:standup', 'carol')",
            [],
        )
        .unwrap();
        drop(conn);
    }
    // Reopening runs the migration: the prefixed legacy rooms become named
    // rooms; fresh typed keys are not namespaced twice.
    for _ in 0..2 {
        let mail = Messaging::open(&path).unwrap();
        assert_eq!(
            mail.channel_members_of("p", "named:card:standup").unwrap(),
            ["alice"]
        );
        assert_eq!(
            mail.channel_members_of("p", "named:named:briefing")
                .unwrap(),
            ["bob"]
        );
        assert_eq!(
            mail.channel_members_of("p", "named:design").unwrap(),
            ["carol"]
        );
        assert_eq!(
            mail.channel_members_of("p", "card:t_abc").unwrap(),
            ["alice"]
        );
        // No double namespacing, and the raw keys are gone.
        assert!(mail
            .channel_members_of("p", "named:named:card:standup")
            .unwrap()
            .is_empty());
        let conn = Connection::open(&path).unwrap();
        let raw: i64 = conn
            .query_row(
                "SELECT count(*) FROM m4_memberships
                 WHERE project = 'p' AND (channel = 'card:standup' OR channel = 'named:briefing')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(raw, 0);
        // Project q has no broadcast evidence: its key is left alone.
        let q: i64 = conn
            .query_row(
                "SELECT count(*) FROM m4_memberships
                 WHERE project = 'q' AND channel = 'card:standup'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(q, 1);
        drop(conn);
        drop(mail);
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn overlapping_broadcast_names_are_remapped_from_the_original_snapshot() {
    let path = scratch_root().join(format!("m100-overlap-{}.sqlite", Uuid::new_v4()));
    seed_legacy_db(&path, &[("p", "alice"), ("p", "bob")]);
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "INSERT INTO m4_broadcasts (dedupe_key, message_id, sender, project, channel, created_at)
         VALUES ('a', 901, 'alice', 'p', 'foo', '2026-01-01T00:00:00Z'),
                ('b', 902, 'bob', 'p', 'named:foo', '2026-01-01T00:00:00Z');
         INSERT INTO m4_memberships (project, channel, worker)
         VALUES ('p','foo','alice'), ('p','named:foo','bob');",
    )
    .unwrap();
    drop(conn);
    for _ in 0..2 {
        let mail = Messaging::open(&path).unwrap();
        assert_eq!(
            mail.channel_members_of("p", "named:foo").unwrap(),
            ["alice"]
        );
        assert_eq!(
            mail.channel_members_of("p", "named:named:foo").unwrap(),
            ["bob"]
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn migration_marker_preserves_overlapping_room_audiences() {
    let path = scratch_root().join(format!("m100-marker-{}.sqlite", Uuid::new_v4()));
    {
        // A genuine legacy database seeded before the marker: a raw key with
        // no broadcast evidence (a feature join), a raw prefixed broadcast
        // key with evidence, and the rooms that must stay separate.
        seed_legacy_db(
            &path,
            &[
                ("p", "alice"),
                ("p", "bob"),
                ("p", "carol"),
                ("p", "dave"),
                ("p", "operator"),
            ],
        );
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO m4_broadcasts (dedupe_key, message_id, sender, project, channel, created_at)
             VALUES ('k1', 900, 'operator', 'p', 'named:foo', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_broadcasts (dedupe_key, message_id, sender, project, channel, created_at)
             VALUES ('k2', 901, 'operator', 'p', 'card:standup', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker) VALUES ('p', 'foo', 'dave')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker)
             VALUES ('p', 'named:foo', 'alice')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker)
             VALUES ('p', 'card:standup', 'carol')",
            [],
        )
        .unwrap();
        drop(conn);
    }
    // First open migrates the legacy snapshot and sets the marker.
    let mail = Messaging::open(&path).unwrap();
    assert_eq!(mail.channel_members_of("p", "card:foo").unwrap(), ["dave"]);
    assert_eq!(
        mail.channel_members_of("p", "named:named:foo").unwrap(),
        ["alice"]
    );
    assert_eq!(
        mail.channel_members_of("p", "named:card:standup").unwrap(),
        ["carol"]
    );
    drop(mail);
    // After the marker, new code creates the typed room 'named:foo' (display
    // "foo") for bob, and a broadcast named like the typed key follows.
    let mail = Messaging::open(&path).unwrap();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO m4_memberships (project, channel, worker)
             VALUES ('p', 'named:foo', 'bob')",
            [],
        )
        .unwrap();
        drop(conn);
    }
    mail.broadcast("operator", "p", "named:foo", "freeze", &["carol"])
        .unwrap();
    drop(mail);
    for _ in 0..2 {
        let mail = Messaging::open(&path).unwrap();
        // The typed room keeps its exact audience; the migrated room only
        // gains the new broadcast's own members.
        assert_eq!(mail.channel_members_of("p", "named:foo").unwrap(), ["bob"]);
        assert_eq!(
            mail.channel_members_of("p", "named:named:foo").unwrap(),
            ["alice", "carol", "operator"]
        );
        assert_eq!(mail.channel_members_of("p", "card:foo").unwrap(), ["dave"]);
        assert_eq!(
            mail.channel_members_of("p", "named:card:standup").unwrap(),
            ["carol"]
        );
        drop(mail);
    }
    std::fs::remove_file(&path).unwrap();
}
