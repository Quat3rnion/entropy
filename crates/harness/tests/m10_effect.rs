use harness::effect::{effect_key, EffectBegin, EffectLedger, EffectStatus};
use harness::types::scratch_root;
use uuid::Uuid;

#[test]
fn duplicate_begin_returns_the_existing_effect() {
    let ledger = EffectLedger::open_in_memory().unwrap();
    let first = ledger.begin("publish", "intent-1").unwrap().into_record();
    let duplicate = ledger.begin("publish", "intent-2").unwrap().into_record();

    assert_eq!(first.key, "publish");
    assert_eq!(first.intent_id, "intent-1");
    assert_eq!(first.status, EffectStatus::Pending);
    assert_eq!(first.result_ref, None);
    assert_eq!(first.completed_at, None);
    assert_eq!(duplicate, first);
    assert_eq!(ledger.get("publish").unwrap(), Some(first));
}

#[test]
fn begin_reports_the_insert_and_later_found_records() {
    let ledger = EffectLedger::open_in_memory().unwrap();
    // The first reservation inserts a new Pending record.
    let EffectBegin::Inserted(reserved) = ledger.begin("publish", "intent-1").unwrap() else {
        panic!("a free key is inserted");
    };
    assert_eq!(reserved.status, EffectStatus::Pending);
    // A later begin for the same key finds the record unchanged, even when
    // the caller claims a different intent.
    assert_eq!(
        ledger.begin("publish", "intent-2").unwrap(),
        EffectBegin::Existing(reserved.clone())
    );
    // The distinction survives a terminal outcome.
    ledger.complete("publish", "downstream-1").unwrap();
    let terminal = ledger.get("publish").unwrap().unwrap();
    assert_eq!(
        ledger.begin("publish", "intent-3").unwrap(),
        EffectBegin::Existing(terminal)
    );
}

#[test]
fn complete_keeps_the_first_downstream_reference() {
    let ledger = EffectLedger::open_in_memory().unwrap();
    let pending = ledger.begin("publish", "intent-1").unwrap().into_record();
    let completed = ledger.complete("publish", "downstream-1").unwrap();

    assert_eq!(completed.status, EffectStatus::Completed);
    assert_eq!(completed.result_ref.as_deref(), Some("downstream-1"));
    assert_eq!(completed.created_at, pending.created_at);
    assert!(completed.completed_at.is_some());
    assert_eq!(
        ledger.complete("publish", "downstream-2").unwrap(),
        completed
    );
    assert_eq!(
        ledger.reconcile("publish", "observed-2").unwrap(),
        completed
    );
    assert_eq!(
        ledger.begin("publish", "intent-2").unwrap().into_record(),
        completed
    );
}

#[test]
fn reconciles_a_pending_effect_from_a_downstream_observation() {
    let ledger = EffectLedger::open_in_memory().unwrap();
    let pending = ledger.begin("publish", "intent-1").unwrap().into_record();
    let reconciled = ledger.reconcile("publish", "observed-1").unwrap();

    assert_eq!(reconciled.status, EffectStatus::Reconciled);
    assert_eq!(reconciled.result_ref.as_deref(), Some("observed-1"));
    assert_eq!(reconciled.created_at, pending.created_at);
    assert!(reconciled.completed_at.is_some());
    assert_eq!(
        ledger.begin("publish", "intent-2").unwrap().into_record(),
        reconciled
    );
    assert_eq!(
        ledger.reconcile("publish", "observed-2").unwrap(),
        reconciled
    );
    assert_eq!(
        ledger.complete("publish", "reported-2").unwrap(),
        reconciled
    );
}

#[test]
fn effects_without_a_downstream_reference_stay_pending() {
    let ledger = EffectLedger::open_in_memory().unwrap();
    assert_eq!(ledger.get("missing").unwrap(), None);
    assert!(ledger.complete("missing", "reported-1").is_err());
    assert!(ledger.reconcile("missing", "observed-1").is_err());
    assert_eq!(ledger.get("missing").unwrap(), None);

    let pending = ledger.begin("publish", "intent-1").unwrap().into_record();
    assert!(ledger.complete("publish", "").is_err());
    assert!(ledger.reconcile("publish", " ").is_err());
    assert_eq!(ledger.get("publish").unwrap(), Some(pending));
}

#[test]
fn preserves_pending_and_terminal_effects_across_reopen() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m10-effect-{}.sqlite", Uuid::new_v4()));
    let (pending, completed, reconciled) = {
        let ledger = EffectLedger::open(&path).unwrap();
        let pending = ledger.begin("pending", "intent-1").unwrap().into_record();
        ledger.begin("completed", "intent-1").unwrap();
        let completed = ledger.complete("completed", "reported-1").unwrap();
        ledger.begin("reconciled", "intent-1").unwrap();
        let reconciled = ledger.reconcile("reconciled", "observed-1").unwrap();
        (pending, completed, reconciled)
    };

    {
        let ledger = EffectLedger::open(&path).unwrap();
        assert_eq!(ledger.get("pending").unwrap(), Some(pending));
        assert_eq!(
            ledger.begin("completed", "intent-2").unwrap().into_record(),
            completed
        );
        assert_eq!(ledger.get("reconciled").unwrap(), Some(reconciled));
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn effect_keys_are_stable_and_preserve_part_boundaries() {
    let parts = ["publish", "repo/1", "release-1"];
    let key = effect_key(&parts);
    assert_eq!(key, effect_key(&parts));
    assert_eq!(
        key,
        "005ef43067607d267d5e0f4fbe3980f4b1bd2fe73894522322579b52a63d3e82"
    );
    assert_ne!(key, effect_key(&["publish", "release-1", "repo/1"]));
    assert_ne!(effect_key(&["a|b", "c"]), effect_key(&["a", "b|c"]));
    assert_ne!(effect_key(&[]), effect_key(&[""]));
}
