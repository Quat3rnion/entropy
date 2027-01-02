use crate::controller::Controller;
use crate::effect::EffectStatus;
use crate::interactions::{Kind, State};
use crate::usage::{UsageRecord, UsageSample};
use chrono::Utc;
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

#[cfg(feature = "surrealdb")]
mod external {
    use crate as harness;
    include!("../../tests/support/surreal.rs");
}

struct StateDir(PathBuf);

impl StateDir {
    fn new() -> Self {
        let path = Controller::scratch("m105-crash");
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for StateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(feature = "surrealdb")]
#[test]
fn usage_snapshot_keeps_page_order_across_a_committed_insert() {
    let dir = StateDir::new();
    std::fs::write(dir.0.join("storage.toml"), "backend = 'surreal-embedded'\n").unwrap();
    let secrets = super::SecretStore::open(&dir.0).unwrap();
    let db = super::Storage::open(&dir.0, &secrets)
        .unwrap()
        .surreal
        .unwrap();
    let insert =
        |key: &str| db.transaction::<(), String>(|tx| tx.create("entropy_usage", key, &key));
    insert("b").unwrap();
    insert("c").unwrap();
    let page = "SELECT VALUE data FROM entropy_usage ORDER BY id LIMIT 1 START $offset";
    db.snapshot(|tx| {
        assert_eq!(tx.value::<Vec<String>>(page, json!({"offset":0}))?, ["b"]);
        insert("a")?;
        assert_eq!(tx.value::<Vec<String>>(page, json!({"offset":1}))?, ["c"]);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        db.read()
            .value::<Vec<String>>(page, json!({"offset":0}))
            .unwrap(),
        ["a"]
    );
}

#[test]
fn storage_config_is_written_and_readable() {
    // The Windows native m58 failure reproduced here: opening the directory
    // for the post-rename flush fails with access denied on Windows.
    let dir = StateDir::new();
    super::configure(&dir.0, "sqlite", &[]).unwrap();
    let config = std::fs::read_to_string(dir.0.join("storage.toml")).unwrap();
    assert!(config.contains("backend"));
}

#[test]
fn commit_acknowledgments_survive_kill_but_open_transaction_does_not() {
    let modes = [
        "sqlite",
        #[cfg(feature = "surrealdb")]
        "surreal-embedded",
        #[cfg(feature = "surrealdb")]
        "surreal-external",
    ];
    let mut count = 0;
    for mode in modes {
        if std::env::var("ENTROPY_STORE_BACKEND").is_ok() {
            println!("Run the cross-backend crash matrix without ENTROPY_STORE_BACKEND.");
            return;
        }
        let dir = StateDir::new();
        #[cfg(feature = "surrealdb")]
        let _external = if mode == "surreal-external" {
            let Some(fixture) = external::Fixture::prepare(&dir.0) else {
                continue;
            };
            Some(fixture)
        } else {
            super::configure(&dir.0, mode, &[]).unwrap();
            None
        };
        #[cfg(not(feature = "surrealdb"))]
        super::configure(&dir.0, mode, &[]).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "storage::tests::crash_writer", "--nocapture"])
            .env("ENTROPY_M105_CRASH_DIR", &dir.0)
            .env_remove("ENTROPY_STORE_BACKEND")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) if line.starts_with("writing ") => {
                        let _ = send.send(line);
                        break;
                    }
                    Ok(line) => println!("child: {line}"),
                    Err(_) => break,
                }
            }
        });
        let writing = receive.recv_timeout(Duration::from_secs(60));
        child.kill().expect("terminate the crash writer");
        let status = child.wait().unwrap();
        let writing = writing
            .unwrap_or_else(|err| panic!("{mode} did not reach its write: {err} ({status})"));
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(status.signal(), Some(9), "{mode}: {status}");
        }
        #[cfg(windows)]
        assert!(!status.success(), "{mode}: {status}");
        let id = writing.strip_prefix("writing ").unwrap();
        let c = Controller::open_fixture(&dir.0, 1).unwrap();
        assert_eq!(c.storage_health.backend, mode);
        assert_eq!(
            c.effects.get("key").unwrap().unwrap().status,
            EffectStatus::Pending
        );
        assert_eq!(c.journal.unresolved().unwrap().len(), 1);
        let usage = c.usage.summary_all().unwrap();
        assert_eq!(usage.records, 1);
        assert_eq!(usage.cost, None);
        assert_eq!(
            c.interactions.get(id).unwrap().unwrap().state,
            State::Answered
        );
        assert!(c.interactions.decline(id).is_err());
        c.journal
            .finish_intent(&c.journal.unresolved().unwrap()[0].id, 0, "after", "log")
            .unwrap();
        assert!(c.journal.unresolved().unwrap().is_empty());
        println!("verified crash recovery for {mode}");
        count += 1;
    }
    assert!(count >= if cfg!(feature = "surrealdb") { 2 } else { 1 });
}

#[test]
fn crash_writer() {
    let Some(dir) = std::env::var_os("ENTROPY_M105_CRASH_DIR") else {
        return;
    };
    let dir = PathBuf::from(dir);
    let c = Controller::open_fixture(&dir, 1).unwrap();
    let intent = c
        .journal
        .begin_intent("card", "attempt", "tool", "args", "before")
        .unwrap();
    c.effects.begin("key", &intent.id).unwrap();
    c.usage
        .record(&UsageRecord {
            id: "intent".into(),
            session_id: "session".into(),
            attempt_id: "attempt".into(),
            agent: "agent".into(),
            model: "unpriced".into(),
            sample: UsageSample::default(),
            recorded_at: Utc::now(),
        })
        .unwrap();
    let item = c
        .interactions
        .create(
            Kind::Render,
            "project",
            None,
            None,
            "agent",
            json!({"await":"now"}),
        )
        .unwrap();
    c.interactions
        .answer(&item.id, json!({"answer":"ok"}), None)
        .unwrap();

    let hold = || -> ! {
        println!("writing {}", item.id);
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    };
    #[cfg(feature = "surrealdb")]
    {
        let secrets = super::SecretStore::open(&dir).unwrap();
        let storage = super::Storage::open(&dir, &secrets).unwrap();
        if let Some(db) = storage.surreal {
            db.transaction::<(), String>(|tx| {
            tx.exec("UPDATE ONLY type::record('entropy_intent', $id) SET data.state='Observed' RETURN NONE",
                json!({"id":intent.id}))?;
            hold()
            }).unwrap();
            return;
        }
    }
    let db = rusqlite::Connection::open(dir.join("journal.db")).unwrap();
    let tx = db.unchecked_transaction().unwrap();
    tx.execute(
        "UPDATE intents SET state='observed' WHERE id=?1",
        [&intent.id],
    )
    .unwrap();
    hold();
}

#[test]
fn finish_subagent_preserves_running_status_when_next_status_is_none() {
    let backends: &[&str] = if cfg!(feature = "surrealdb") {
        &["sqlite", "surreal-embedded"]
    } else {
        &["sqlite"]
    };
    for backend in backends {
        let dir = StateDir::new();
        std::fs::write(
            dir.0.join("storage.toml"),
            format!("backend = '{backend}'\n"),
        )
        .unwrap();
        let c = Controller::open_fixture(&dir.0, 1).unwrap();
        let project = c.board.create_project("subagent-status").unwrap();
        let parent = c.sessions.create("parent", &project.id, "goal").unwrap();
        let (child, index) = c
            .sessions
            .create_child("child", &parent, "subgoal", None, "call-1", "desc")
            .unwrap();
        assert_eq!(child.status, crate::sessions::SessionStatus::Running);
        c.sessions
            .finish_subagent(
                &parent.id,
                index,
                "progress text",
                &child,
                "non-empty thinking",
                None,
                None,
            )
            .unwrap();
        let reloaded = c.sessions.get(&child.id).unwrap().unwrap();
        assert_eq!(
            reloaded.status,
            crate::sessions::SessionStatus::Running,
            "{backend}: finish_subagent(..., None) with thinking must preserve running status"
        );
    }
}
