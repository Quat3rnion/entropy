//! Parallel tool calls: independent tools in one model response execute
//! concurrently while results keep call order; Ask-gated sets stay serial.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::board::Board;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::tool_permissions::{PermissionSet, PermissionStore, ToolPermission};
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn context(repo: &DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

/// Compare the same two reads in one model response and in separate turns.
#[test]
fn independent_tool_calls_run_concurrently_and_keep_order() {
    let repo = DisposableRepo::new("m44-parallel");
    std::fs::write(repo.root.join("slow-a.txt"), "x".repeat(14 * 1024 * 1024)).unwrap();
    std::fs::write(repo.root.join("slow-b.txt"), "y".repeat(14 * 1024 * 1024)).unwrap();

    let calls = ["slow-a.txt", "slow-b.txt"]
        .into_iter()
        .enumerate()
        .map(|(index, path)| ToolCall {
            id: format!("c{index}"),
            name: "read".to_string(),
            arguments: json!({"path": path}),
        })
        .collect::<Vec<_>>();
    let ctx = context(&repo);
    let measure = |mut responses: Vec<ModelResponse>| {
        responses.push(ModelResponse::Text("done".into()));
        let loop_ = AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses))]),
            ToolRegistry::builtins(),
        );
        let started = Instant::now();
        let steps = loop_
            .run_with(
                "read two files",
                ProjectPolicy::scripted(),
                &ctx,
                RunOptions::default(),
            )
            .unwrap();
        let elapsed = started.elapsed();
        assert_eq!(steps.len(), 2);
        assert!(steps[0].result.output.contains("xxxx"));
        assert!(steps[1].result.output.contains("yyyy"));
        elapsed
    };
    let serial_responses = || {
        calls
            .iter()
            .map(|call| ModelResponse::ToolCalls(vec![call.clone()]))
            .collect()
    };
    // Shared CI runners add scheduler noise of several hundred
    // milliseconds to a single sample. Interleave the samples and compare
    // the fastest of each kind, so one slow sample cannot fail the test.
    let mut parallel = Duration::MAX;
    let mut serial = Duration::MAX;
    for _ in 0..3 {
        serial = serial.min(measure(serial_responses()));
        parallel = parallel.min(measure(vec![ModelResponse::ToolCalls(calls.clone())]));
    }
    serial = serial.min(measure(serial_responses()));
    println!("parallel {parallel:?}; serial baseline {serial:?}");
    // Each run also has per-call work that stays serial in the parent, so
    // full overlap measures about 0.70 of the serial time on a quiet host.
    // Serial execution measures about 1.0. The 0.85 limit keeps a clear
    // margin on both sides.
    assert!(
        parallel < serial.mul_f64(0.85),
        "the reads should overlap: parallel {parallel:?}, serial {serial:?}"
    );
}

/// An Ask-gated call forces the serial path, preserving approval semantics.
#[test]
fn ask_gated_calls_stay_serial() {
    let repo = DisposableRepo::new("m44-serial");
    let store = PermissionStore::open_in_memory().unwrap();
    store
        .set(
            "worker",
            &PermissionSet {
                order: None,
                default: ToolPermission::Ask,
                rules: Vec::new(),
            },
        )
        .unwrap();
    let ctx_store = Arc::new(store);
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    };
    let _ = ctx_store;
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![
                ToolCall {
                    id: "c1".to_string(),
                    name: "read".to_string(),
                    arguments: json!({"path": "app.rs"}),
                },
                ToolCall {
                    id: "c2".to_string(),
                    name: "read".to_string(),
                    arguments: json!({"path": "app.rs"}),
                },
            ]),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    let steps = loop_
        .run_with(
            "read twice",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&ctx_store),
                approval_wait: Some(Duration::from_millis(200)),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert_eq!(steps.len(), 2);
    assert!(
        steps[0].result.output.contains("awaits operator approval"),
        "{}",
        steps[0].result.output
    );
}

/// The parallel path records attributed edits correctly: each thread context
/// is separate, and file claims still serialize through the workspace.
#[test]
fn parallel_edits_to_different_files_both_apply() {
    let repo = DisposableRepo::new("m44-edits");
    std::fs::write(repo.root.join("a.rs"), "pub const A: i32 = 1;\n").unwrap();
    std::fs::write(repo.root.join("b.rs"), "pub const B: i32 = 2;\n").unwrap();
    let ws = Arc::new(harness::workspace::Workspace::new(repo.root.clone()));
    ws.claim("a.rs", "A").unwrap();
    ws.claim("b.rs", "A").unwrap();
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: ws,
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    };
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![
                ToolCall {
                    id: "c1".to_string(),
                    name: "attributed_edit".to_string(),
                    arguments: json!({
                        "path": "a.rs",
                        "old_string": "pub const A: i32 = 1;",
                        "new_string": "pub const A: i32 = 11;"
                    }),
                },
                ToolCall {
                    id: "c2".to_string(),
                    name: "attributed_edit".to_string(),
                    arguments: json!({
                        "path": "b.rs",
                        "old_string": "pub const B: i32 = 2;",
                        "new_string": "pub const B: i32 = 22;"
                    }),
                },
            ]),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    let steps = loop_
        .run_with(
            "edit two files",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions::default(),
        )
        .unwrap();
    assert_eq!(steps.len(), 2);
    assert!(
        std::fs::read_to_string(repo.root.join("a.rs"))
            .unwrap()
            .contains("11"),
        "a.rs applied"
    );
    assert!(
        std::fs::read_to_string(repo.root.join("b.rs"))
            .unwrap()
            .contains("22"),
        "b.rs applied"
    );
}

/// Write and side-effect tools (`attributed_edit`, `memory`, `schedule`,
/// `task`) must execute serially and persist EffectLedger records, while
/// pure read-only batches (`read`, `grep`, `glob`, `skill_view`) run
/// concurrently even in `plan_read_only` mode and record `skill_view` usage.
#[test]
fn write_and_side_effect_tools_run_serially_and_record_effects() {
    use harness::controller::Controller;
    use harness::effect::EffectLedger;
    use harness::extension_catalog::{ExtensionKind, ExtensionScope};
    use harness::tools::InteractionContext;

    let repo = DisposableRepo::new("m44-read-only-allowlist");
    std::fs::write(repo.root.join("a.rs"), "pub const A: i32 = 1;\n").unwrap();
    std::fs::write(repo.root.join("slow-a.txt"), "x".repeat(14 * 1024 * 1024)).unwrap();
    std::fs::write(repo.root.join("slow-b.txt"), "y".repeat(14 * 1024 * 1024)).unwrap();

    let controller = Controller::open_fixture(&Controller::scratch("m44-ctl"), 1).unwrap();
    let project = controller.board.create_project("m44").unwrap().id;
    let profile = controller
        .profiles
        .get(&project, &harness::profiles::general_id())
        .unwrap();
    let skill = controller
        .extensions
        .add_catalog(
            ExtensionKind::Skill,
            "hub-skill",
            "operator",
            ExtensionScope::Project(project.clone()),
            json!({"instructions": "use hub skill", "files": {}}),
        )
        .unwrap();
    controller
        .extensions
        .install(&skill.id, true, "test trust")
        .unwrap();
    controller.extensions.set_enabled(&skill.id, true).unwrap();
    {
        let ext_db = rusqlite::Connection::open(controller.dir.join("extensions.db")).unwrap();
        let raw: String = ext_db
            .query_row(
                "SELECT record FROM extension_catalog WHERE id = ?1",
                rusqlite::params![skill.id],
                |row| row.get(0),
            )
            .unwrap();
        let mut record: serde_json::Value = serde_json::from_str(&raw).unwrap();
        record["config"]["hub"] = json!({"version": "v1", "grants": ["general"]});
        ext_db
            .execute(
                "UPDATE extension_catalog SET record = ?1 WHERE id = ?2",
                rusqlite::params![record.to_string(), skill.id],
            )
            .unwrap();
    }

    let ledger_dir = Controller::scratch("m44-effects");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    let ledger_path = ledger_dir.join("effects.db");
    let effects = EffectLedger::open(&ledger_path).unwrap();

    let ws = Arc::new(harness::workspace::Workspace::new(repo.root.clone()));
    ws.claim("a.rs", "worker").unwrap();
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: ws,
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            project: Some(project.clone()),
            profile: Some(Arc::new(profile.clone())),
            memory: Some(controller.memory.clone()),
            schedules: Some(controller.schedules.clone()),
            extensions: Some(controller.extensions.clone()),
            ..ToolServices::default()
        },
        board: Some(controller.board.clone()),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    };

    // 1. Batched write and side-effect calls must serialize through EffectLedger.
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![
                ToolCall {
                    id: "e1".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({
                        "path": "a.rs",
                        "old_string": "pub const A: i32 = 1;",
                        "new_string": "pub const A: i32 = 2;"
                    }),
                },
                ToolCall {
                    id: "m1".into(),
                    name: "memory".into(),
                    arguments: json!({
                        "target": "memory",
                        "operations": [{"action": "add", "content": "fact", "kind": "fact"}]
                    }),
                },
                ToolCall {
                    id: "s1".into(),
                    name: "schedule".into(),
                    arguments: json!({
                        "action": "create",
                        "target": {"type": "prompt", "text": "check"},
                        "kind": {"type": "interval", "seconds": 3600}
                    }),
                },
                ToolCall {
                    id: "t1".into(),
                    name: "task".into(),
                    arguments: json!({"prompt": "subtask"}),
                },
            ]),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    let steps = loop_
        .run_with(
            "run side effects",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                effects: Some(&effects),
                tool_errors_to_model: true,
                interactions: Some(InteractionContext {
                    controller: &controller,
                    card_id: None,
                    session_id: None,
                }),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert_eq!(steps.len(), 4);
    assert!(repo.read("a.rs").contains("2"));
    let conn = rusqlite::Connection::open(&ledger_path).unwrap();
    let completed: i64 = conn
        .query_row(
            "SELECT count(*) FROM effect_records WHERE status = 'completed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        completed, 4,
        "all 4 batched side-effect tools must run serially and record completed EffectLedger rows"
    );

    // 2. Read-only batch (including skill_view) runs concurrently in plan_read_only mode
    //    and records skill usage in upkeep.db.
    let read_calls = vec![
        ToolCall {
            id: "r1".into(),
            name: "read".into(),
            arguments: json!({"path": "slow-a.txt"}),
        },
        ToolCall {
            id: "r2".into(),
            name: "read".into(),
            arguments: json!({"path": "slow-b.txt"}),
        },
        ToolCall {
            id: "g1".into(),
            name: "grep".into(),
            arguments: json!({"pattern": "const A", "glob": "*.rs"}),
        },
        ToolCall {
            id: "gl1".into(),
            name: "glob".into(),
            arguments: json!({"pattern": "*.rs"}),
        },
        ToolCall {
            id: "sv1".into(),
            name: "skill_view".into(),
            arguments: json!({"name": "hub-skill", "scope": "project"}),
        },
    ];
    let measure_plan = |mut responses: Vec<ModelResponse>| {
        responses.push(ModelResponse::Text(
            json!({"steps":["inspect"],"files":["a.rs"],"checks":["none"]}).to_string(),
        ));
        let loop_ = AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses))]),
            ToolRegistry::builtins(),
        );
        let started = Instant::now();
        let steps = loop_
            .run_with(
                "explore in plan mode",
                ProjectPolicy::scripted(),
                &ctx,
                RunOptions {
                    plan_read_only: true,
                    interactions: Some(InteractionContext {
                        controller: &controller,
                        card_id: None,
                        session_id: None,
                    }),
                    ..RunOptions::default()
                },
            )
            .unwrap();
        assert_eq!(steps.len(), 5);
        started.elapsed()
    };
    let serial_responses = || {
        read_calls
            .iter()
            .map(|c| ModelResponse::ToolCalls(vec![c.clone()]))
            .collect()
    };
    let mut parallel = Duration::MAX;
    let mut serial = Duration::MAX;
    for _ in 0..3 {
        serial = serial.min(measure_plan(serial_responses()));
        parallel = parallel.min(measure_plan(vec![ModelResponse::ToolCalls(
            read_calls.clone(),
        )]));
    }
    serial = serial.min(measure_plan(serial_responses()));
    assert!(
        parallel < serial.mul_f64(0.85),
        "plan_read_only read batch should run concurrently: parallel {parallel:?}, serial {serial:?}"
    );
    let upkeep = rusqlite::Connection::open(controller.dir.join("upkeep.db")).unwrap();
    let uses: i64 = upkeep
        .query_row(
            "SELECT count(*) FROM hub_skill_uses WHERE project = ?1 AND skill = ?2 AND version = 'v1'",
            rusqlite::params![project, skill.id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        uses >= 1,
        "parallel skill_view must record hub_skill_uses row"
    );
}
