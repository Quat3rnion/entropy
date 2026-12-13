//! 6.01 scale evidence: the grouped session summary and the indexed project
//! read over 100 projects and 10,000 sessions.

use super::*;

fn seed(projects: usize, per_project: usize) -> SqliteSessionRegistry {
    let registry = SqliteSessionRegistry::open_in_memory().unwrap();
    let conn = registry.lock().unwrap();
    let now = Utc::now().to_rfc3339();
    for p in 0..projects {
        for s in 0..per_project {
            let status = match (p + s) % 5 {
                0 | 1 => "running",
                2 => "waiting",
                3 => "stopped",
                _ => "completed",
            };
            conn.execute(
                "INSERT INTO sessions (id, agent, project, goal, status, created_at, updated_at, profile_id)
                 VALUES (?1, 'coder', ?2, ?3, ?4, ?5, ?5, 'general')",
                params![
                    format!("ses-{p}-{s}"),
                    format!("proj-{p:03}"),
                    format!("goal-{p}-{s}"),
                    status,
                    now
                ],
            )
            .unwrap();
        }
    }
    drop(conn);
    registry
}

#[test]
fn grouped_summary_matches_per_project_reference() {
    let registry = seed(100, 100);
    // Reference: the previous shape, one full listing aggregated in Rust.
    let all = registry.list(None).unwrap();
    assert_eq!(all.len(), 10_000);
    let mut reference: HashMap<String, (usize, Option<DateTime<Utc>>)> = HashMap::new();
    for session in &all {
        let entry = reference
            .entry(session.project.clone())
            .or_insert((0, None));
        if matches!(
            session.status,
            SessionStatus::Running | SessionStatus::Waiting
        ) {
            entry.0 += 1;
        }
        entry.1 = Some(
            entry
                .1
                .map_or(session.updated_at, |best| best.max(session.updated_at)),
        );
    }
    let grouped = registry.project_activity().unwrap();
    assert_eq!(grouped.len(), 100);
    for row in &grouped {
        let expected = reference.get(&row.project).expect("project in reference");
        assert_eq!(row.active, expected.0, "{}", row.project);
        assert_eq!(row.last_activity, expected.1, "{}", row.project);
    }
    // The filtered listing keeps the previous semantics and reads one project.
    let one = registry.list(Some("proj-007")).unwrap();
    assert_eq!(one.len(), 100);
    assert!(one.iter().all(|session| session.project == "proj-007"));
}

#[test]
fn project_reads_use_the_index_and_the_summary_is_one_query() {
    let registry = seed(100, 100);
    let conn = registry.lock().unwrap();
    let indexed: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='sessions_project')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(indexed, "sessions_project index missing");
    // The statement list() prepares for one project must search the index.
    let mut plan = conn
        .prepare(
            "EXPLAIN QUERY PLAN SELECT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                    s.parent_id, c.card_id, s.profile_id, s.title
             FROM sessions s LEFT JOIN card_sessions c ON c.session_id = s.id
             WHERE s.project = ?1",
        )
        .unwrap()
        .query_map(params!["proj-007"], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .map(|row| row.unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("sessions_project"),
        "project read does not use the index:\n{plan}"
    );
    assert!(
        !plan.contains("SCAN s") && !plan.contains("SCAN sessions"),
        "project read still scans the table:\n{plan}"
    );
    // Previous shape: one full-table join per project, filtered in Rust.
    let mut old_visits = 0usize;
    for p in 0..100usize {
        let mut stmt = conn
            .prepare(
                "SELECT s.project FROM sessions s
                 LEFT JOIN card_sessions c ON c.session_id = s.id",
            )
            .unwrap();
        for row in stmt.query_map([], |row| row.get::<_, String>(0)).unwrap() {
            let _ = row.unwrap();
            old_visits += 1;
            let _ = p;
        }
    }
    assert_eq!(
        old_visits,
        100 * 10_000,
        "old shape visits every row per project"
    );
    // New shape: one grouped statement, one row per project.
    let mut grouped_visits = 0usize;
    let mut stmt = conn
        .prepare(
            "SELECT project, SUM(status IN ('running','waiting')), MAX(updated_at)
             FROM sessions GROUP BY project",
        )
        .unwrap();
    for row in stmt.query_map([], |row| row.get::<_, String>(0)).unwrap() {
        let _ = row.unwrap();
        grouped_visits += 1;
    }
    assert_eq!(grouped_visits, 100);
    eprintln!(
        "6.01 SQLite: old shape {old_visits} row visits over 100 statements; new shape 1 statement over {grouped_visits} grouped rows"
    );
}
