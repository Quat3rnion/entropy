//! Live session registry and injection delivery state.

use harness::sessions::{InjectionKind, InjectionState, SessionRegistry, SessionStatus};
use harness::types::scratch_root;
use uuid::Uuid;

#[test]
fn session_transcript_and_injection_survive_restart() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m9-session-{}.db", Uuid::new_v4()));

    let id = {
        let registry = SessionRegistry::open(&path).unwrap();
        let session = registry.create("coder", "demo", "fix add()").unwrap();
        assert_eq!(session.status, SessionStatus::Running);
        registry.append(&session.id, "user", "start").unwrap();
        registry
            .append(&session.id, "assistant", "reading files")
            .unwrap();
        let injection = registry
            .inject(&session.id, InjectionKind::Steer, "use the contract")
            .unwrap();
        assert_eq!(injection.state, InjectionState::Pending);
        assert_eq!(registry.injections(&session.id).unwrap().len(), 1);
        session.id
    };

    {
        let reopened = SessionRegistry::open(&path).unwrap();
        assert_eq!(reopened.get(&id).unwrap().unwrap().agent, "coder");
        assert_eq!(reopened.transcript(&id).unwrap().len(), 2);
        let taken = reopened.take_injection(&id).unwrap().unwrap();
        assert_eq!(taken.state, InjectionState::Delivered);
        assert!(taken.delivered_at.is_some());
        assert!(reopened.take_injection(&id).unwrap().is_none());

        let stop = reopened.inject(&id, InjectionKind::Stop, "").unwrap();
        reopened.set_status(&id, SessionStatus::Stopped).unwrap();
        assert!(reopened.is_stopped(&id));
        assert_eq!(stop.kind, InjectionKind::Stop);
        assert_eq!(reopened.list(Some("demo")).unwrap().len(), 1);
        assert!(reopened.list(Some("other")).unwrap().is_empty());
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn queue_and_stop_are_distinct_from_steer() {
    let registry = SessionRegistry::open_in_memory().unwrap();
    let session = registry.create("worker", "p", "goal").unwrap();
    let steer = registry
        .inject(&session.id, InjectionKind::Steer, "new direction")
        .unwrap();
    let queue = registry
        .inject(&session.id, InjectionKind::Queue, "after this turn")
        .unwrap();
    let stop = registry
        .inject(&session.id, InjectionKind::Stop, "")
        .unwrap();
    assert_ne!(steer.kind, queue.kind);
    assert_ne!(queue.kind, stop.kind);
    assert_eq!(registry.injections(&session.id).unwrap().len(), 3);
    assert_eq!(
        registry.take_injection(&session.id).unwrap().unwrap().id,
        steer.id
    );
}
