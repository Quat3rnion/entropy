use chrono::{DateTime, Utc};
use harness::scheduler::{ScheduleKind, ScheduleStore};

fn utc(value: &str) -> DateTime<Utc> {
    value.parse().unwrap()
}

#[test]
fn creates_enabled_interval_from_the_given_instant() {
    let store = ScheduleStore::open_in_memory().unwrap();
    let kind = ScheduleKind::Interval { seconds: 42 };
    let schedule = store
        .create(
            "card-1",
            "project-1",
            kind.clone(),
            utc("2026-11-29T08:00:00.123Z"),
        )
        .unwrap();

    assert_eq!(schedule.card_id, "card-1");
    assert_eq!(schedule.project_id, "project-1");
    assert_eq!(schedule.kind, kind);
    assert!(schedule.enabled);
    assert_eq!(schedule.next_at, utc("2026-11-29T08:00:42.123Z"));
    assert_eq!(schedule.last_at, None);
    assert_eq!(
        serde_json::to_value(kind).unwrap(),
        serde_json::json!({"type": "interval", "seconds": 42})
    );
}

#[test]
fn creates_daily_at_the_next_utc_occurrence() {
    let store = ScheduleStore::open_in_memory().unwrap();
    let kind = ScheduleKind::Daily {
        time: "09:30".into(),
    };
    let cases = [
        ("2026-11-29T09:29:59.999Z", "2026-11-29T09:30:00Z"),
        ("2026-11-29T09:30:00Z", "2026-11-30T09:30:00Z"),
        ("2026-12-31T09:30:00.001Z", "2027-01-01T09:30:00Z"),
    ];
    for (from, next) in cases {
        let schedule = store
            .create("card", "project", kind.clone(), utc(from))
            .unwrap();
        assert_eq!(schedule.next_at, utc(next));
    }
    assert_eq!(
        serde_json::to_value(kind).unwrap(),
        serde_json::json!({"type": "daily", "time": "09:30"})
    );
}

#[test]
fn rejects_times_not_written_as_hh_mm_in_range() {
    let store = ScheduleStore::open_in_memory().unwrap();
    for time in [
        "", "9:30", "09:3", "09:30:00", " 09:30", "24:00", "13:60", "ab:cd", "12-30",
    ] {
        assert!(
            store
                .create(
                    "card",
                    "project",
                    ScheduleKind::Daily { time: time.into() },
                    utc("2026-11-29T08:00:00Z"),
                )
                .is_err(),
            "accepted invalid time {time:?}"
        );
    }
}

#[test]
fn lists_by_project_and_finds_due_schedules_in_time_order() {
    let store = ScheduleStore::open_in_memory().unwrap();
    let kind = ScheduleKind::Interval { seconds: 1 };
    let late = store
        .create("late", "ops", kind.clone(), utc("2026-11-29T08:00:00.9Z"))
        .unwrap();
    let middle = store
        .create("middle", "dev", kind.clone(), utc("2026-11-29T08:00:00.2Z"))
        .unwrap();
    let early = store
        .create("early", "ops", kind, utc("2026-11-29T08:00:00.1Z"))
        .unwrap();

    assert_eq!(store.list(None).unwrap().len(), 3);
    assert_eq!(store.list(Some("dev")).unwrap(), vec![middle.clone()]);
    assert!(store.list(Some("missing")).unwrap().is_empty());
    assert!(store
        .due(utc("2026-11-29T08:00:01.099999999Z"))
        .unwrap()
        .is_empty());
    assert_eq!(
        store.due(utc("2026-11-29T08:00:01.2Z")).unwrap(),
        vec![early.clone(), middle.clone()]
    );
    assert_eq!(
        store.due(utc("2026-11-29T08:00:02Z")).unwrap(),
        vec![early, middle, late]
    );
}

#[test]
fn mark_run_advances_from_the_actual_run_time() {
    let store = ScheduleStore::open_in_memory().unwrap();
    let cases = [
        (
            ScheduleKind::Interval { seconds: 0 },
            "2026-11-29T09:30:01.123Z",
        ),
        (
            ScheduleKind::Interval { seconds: 42 },
            "2026-11-29T09:30:42.123Z",
        ),
        (
            ScheduleKind::Daily {
                time: "09:30".into(),
            },
            "2026-11-30T09:30:00Z",
        ),
    ];
    let from = utc("2026-11-29T08:00:00.123Z");
    let now = utc("2026-11-29T09:30:00.123Z");
    for (kind, next) in cases {
        let schedule = store.create("card", "project", kind, from).unwrap();
        if schedule.kind == (ScheduleKind::Interval { seconds: 0 }) {
            assert_eq!(schedule.next_at, from);
        }
        let run = store.mark_run(&schedule.id, now).unwrap();
        assert_eq!(run.id, schedule.id);
        assert_eq!(run.kind, schedule.kind);
        assert_eq!(run.last_at, Some(now));
        assert_eq!(run.next_at, utc(next));
    }
    assert!(store.due(now).unwrap().is_empty());
    assert!(store.mark_run("missing", now).is_err());
}

#[test]
fn disabling_keeps_the_schedule_configured_but_hides_it_from_due_work() {
    let store = ScheduleStore::open_in_memory().unwrap();
    let from = utc("2026-11-29T08:00:00Z");
    let now = utc("2026-11-29T08:05:00Z");
    let schedule = store
        .create(
            "card",
            "project",
            ScheduleKind::Interval { seconds: 60 },
            from,
        )
        .unwrap();

    let disabled = store.set_enabled(&schedule.id, false).unwrap();
    assert!(!disabled.enabled);
    assert_eq!(disabled.next_at, schedule.next_at);
    assert_eq!(store.list(Some("project")).unwrap(), vec![disabled]);
    assert!(store.due(now).unwrap().is_empty());

    let enabled = store.set_enabled(&schedule.id, true).unwrap();
    assert_eq!(enabled, schedule);
    assert_eq!(store.due(now).unwrap(), vec![schedule]);
    assert!(store.set_enabled("missing", true).is_err());
}

#[test]
fn persists_config_and_run_state_and_does_not_restore_deleted_entries() {
    let scratch = std::path::Path::new("/arboretum").join(format!(
        "entropy-m19-schedule-test-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&scratch).unwrap();
    let path = scratch.join("schedules.sqlite");
    let from = utc("2026-11-29T08:00:00Z");
    let now = utc("2026-11-29T08:07:00.123456789Z");
    let saved = {
        let store = ScheduleStore::open(&path).unwrap();
        let schedule = store
            .create(
                "card",
                "project",
                ScheduleKind::Interval { seconds: 60 },
                from,
            )
            .unwrap();
        store.mark_run(&schedule.id, now).unwrap();
        store.set_enabled(&schedule.id, false).unwrap()
    };
    {
        let store = ScheduleStore::open(&path).unwrap();
        assert_eq!(store.list(None).unwrap(), vec![saved.clone()]);
        assert_eq!(saved.last_at, Some(now));
        assert_eq!(saved.next_at, utc("2026-11-29T08:08:00.123456789Z"));
        assert!(store.due(utc("2026-11-30T00:00:00Z")).unwrap().is_empty());
        store.delete(&saved.id).unwrap();
    }
    assert!(ScheduleStore::open(&path)
        .unwrap()
        .list(None)
        .unwrap()
        .is_empty());
    std::fs::remove_dir_all(scratch).unwrap();
}
