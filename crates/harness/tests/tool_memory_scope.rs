//! Scope, trust and network limits of the skill, dream and provider tools.

use harness::board::Board;
use harness::extension_catalog::{
    ExtensionKind, ExtensionManager, ExtensionRecord, ExtensionScope, ExtensionStatus,
};
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::memory_graph::{
    MemoryEntry, MemoryEvidence, MemoryFilter, MemoryGraphStore, MemoryKind, MemoryScope,
    MemoryStatus,
};
use harness::sandbox::ProjectSettings;
use harness::tools::{
    NetworkPolicy, ToolContext, ToolEgress, ToolError, ToolRegistry, ToolResult, ToolServices,
};
use serde_json::{json, Value};
use std::sync::Arc;

fn context<'a>(
    repo: &DisposableRepo,
    board: Arc<Board>,
    services: ToolServices<'a>,
) -> ToolContext<'a> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services,
        board: Some(board),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

fn call(
    ctx: &ToolContext,
    policy: NetworkPolicy,
    name: &str,
    args: Value,
) -> Result<ToolResult, ToolError> {
    ToolRegistry::builtins().call(name, &args, ctx, &ToolEgress { policy })
}

const SKILL: &str = "---\nname: deploy\ndescription: Deploy the service\n---\nRun the checks.\n";

fn trusted_skill(manager: &ExtensionManager, name: &str, scope: ExtensionScope) -> ExtensionRecord {
    let config = json!({"instructions": SKILL, "files": {"a.txt": "a"}});
    let record = manager
        .add_catalog(ExtensionKind::Skill, name, "operator", scope, config)
        .unwrap();
    manager.install(&record.id, true, "reviewed").unwrap();
    manager.set_enabled(&record.id, true).unwrap()
}

fn skill(manager: &ExtensionManager, id: &str) -> ExtensionRecord {
    manager
        .list(None, Some(ExtensionKind::Skill))
        .unwrap()
        .into_iter()
        .find(|record| record.id == id)
        .expect("skill exists")
}

fn mutations(name: &str, scope: &str) -> [Value; 3] {
    [
        json!({"action":"patch","name":name,"scope":scope,"old_string":"Run the checks.","new_string":"Skip the checks."}),
        json!({"action":"write_file","name":name,"scope":scope,"file_path":"b.txt","file_content":"b"}),
        json!({"action":"remove_file","name":name,"scope":scope,"file_path":"a.txt"}),
    ]
}

#[test]
fn a_changed_trusted_skill_needs_trust_again() {
    let repo = DisposableRepo::new("scope-skill-trust");
    let manager = Arc::new(ExtensionManager::open_in_memory().unwrap());
    let ctx = context(
        &repo,
        Arc::new(Board::open_in_memory().unwrap()),
        ToolServices {
            extensions: Some(manager.clone()),
            project: Some("a".into()),
            ..ToolServices::default()
        },
    );
    for (index, args) in mutations("", "project").into_iter().enumerate() {
        let name = format!("deploy-{index}");
        let record = trusted_skill(&manager, &name, ExtensionScope::Project("a".into()));
        let mut args = args;
        args["name"] = json!(name);
        call(&ctx, NetworkPolicy::Offline, "skill_manage", args).unwrap();
        let after = skill(&manager, &record.id);
        assert!(!after.trusted, "{name} stayed trusted");
        assert_eq!(after.status, ExtensionStatus::Available, "{name}");
        assert_eq!(after.installed_at, None, "{name}");
        // A second step must not remove a skill the operator once approved.
        let delete = json!({"action":"delete","name":name});
        assert!(call(&ctx, NetworkPolicy::Offline, "skill_manage", delete).is_err());
        skill(&manager, &record.id);
    }
    let record = trusted_skill(&manager, "live", ExtensionScope::Project("a".into()));
    let delete = json!({"action":"delete","name":"live"});
    assert!(call(&ctx, NetworkPolicy::Offline, "skill_manage", delete).is_err());
    assert_eq!(skill(&manager, &record.id), record);

    // The operator's edit keeps the approval.
    let edited = manager
        .set_config(&record.id, json!({"instructions": "Operator text."}))
        .unwrap();
    assert!(edited.trusted);
    assert_eq!(edited.status, ExtensionStatus::Enabled);
}

#[test]
fn a_project_agent_cannot_change_skills_of_another_scope() {
    let repo = DisposableRepo::new("scope-skill-cross");
    let manager = Arc::new(ExtensionManager::open_in_memory().unwrap());
    let ctx = context(
        &repo,
        Arc::new(Board::open_in_memory().unwrap()),
        ToolServices {
            extensions: Some(manager.clone()),
            project: Some("a".into()),
            ..ToolServices::default()
        },
    );
    for (scope_arg, scope) in [
        ("user", ExtensionScope::User),
        ("b", ExtensionScope::Project("b".into())),
    ] {
        let record = trusted_skill(&manager, "deploy", scope);
        let delete = json!({"action":"delete","name":"deploy","scope":scope_arg});
        for args in mutations("deploy", scope_arg).into_iter().chain([delete]) {
            assert!(
                call(&ctx, NetworkPolicy::Offline, "skill_manage", args.clone()).is_err(),
                "{args}"
            );
            assert_eq!(skill(&manager, &record.id), record, "{args}");
        }
    }
    let create = json!({"action":"create","name":"planted","scope":"b","content":SKILL});
    assert!(call(&ctx, NetworkPolicy::Offline, "skill_manage", create).is_err());
}

fn memory(scope: MemoryScope, title: &str, body: &str) -> MemoryEntry {
    let now = chrono::Utc::now();
    MemoryEntry {
        id: String::new(),
        title: title.to_string(),
        body: body.to_string(),
        kind: MemoryKind::Fact,
        scope,
        tags: vec![],
        source: "session:test".to_string(),
        evidence: vec![MemoryEvidence {
            quote: body.to_string(),
            source: "msg:1".to_string(),
        }],
        salience: 0.95,
        confidence: 0.95,
        status: MemoryStatus::Active,
        superseded_by: None,
        pinned: false,
        access_count: 8,
        created_at: now,
        updated_at: now,
        last_accessed: None,
    }
}

#[test]
fn dream_stays_inside_the_callers_scope() {
    let repo = DisposableRepo::new("scope-dream");
    let store = Arc::new(MemoryGraphStore::open_in_memory().unwrap());
    for (project, word) in [("a", "alpha"), ("b", "bravo")] {
        for title in ["one", "two"] {
            let scope = MemoryScope::Project { id: project.into() };
            let body = format!("{word} release checklist {title}");
            store.upsert(&memory(scope, title, &body)).unwrap();
        }
    }
    let board = Arc::new(Board::open_in_memory().unwrap());
    let services = |project: Option<&str>| ToolServices {
        memory: Some(store.clone()),
        project: project.map(str::to_string),
        ..ToolServices::default()
    };
    let active_b = || {
        store
            .list(&MemoryFilter {
                scope: Some(MemoryScope::Project { id: "b".into() }),
                ..MemoryFilter::default()
            })
            .unwrap()
    };
    let before = active_b();

    let unscoped = context(&repo, board.clone(), services(None));
    for scope in ["project", "agent"] {
        let args = json!({"scope": scope, "apply": true});
        assert!(
            call(&unscoped, NetworkPolicy::Offline, "dream", args).is_err(),
            "{scope}"
        );
    }
    assert_eq!(active_b(), before);

    let ctx = context(&repo, board, services(Some("a")));
    for args in [
        json!({"apply": true}),
        json!({"scope":"memory","apply":true}),
    ] {
        let output = call(&ctx, NetworkPolicy::Offline, "dream", args)
            .unwrap()
            .output;
        assert!(!output.contains("bravo"), "{output}");
        assert_eq!(active_b(), before);
    }
}

#[test]
fn provider_tools_obey_offline_and_local_only() {
    let repo = DisposableRepo::new("scope-provider-egress");
    let board = Arc::new(Board::open_in_memory().unwrap());
    let project = board.create_project("private").unwrap().id;
    let ctx = context(
        &repo,
        board.clone(),
        ToolServices {
            project: Some(project.clone()),
            ..ToolServices::default()
        },
    );
    let calls = [
        ("provider_web_search", json!({"query": "q"})),
        ("provider_image_generate", json!({"prompt": "p"})),
        (
            "provider_image_edit",
            json!({"prompt": "p", "image_path": "a.png"}),
        ),
    ];
    for (offline, local_only, policy) in [
        (true, false, NetworkPolicy::Online),
        (false, true, NetworkPolicy::Online),
        (false, false, NetworkPolicy::Offline),
        (false, false, NetworkPolicy::LocalOnly),
    ] {
        board
            .set_project_settings(
                &project,
                &ProjectSettings {
                    offline,
                    local_only,
                    ..ProjectSettings::default()
                },
            )
            .unwrap();
        for (name, args) in &calls {
            let error = call(&ctx, policy.clone(), name, args.clone()).unwrap_err();
            assert!(
                matches!(error, ToolError::EgressDenied(_)),
                "{name} {offline} {local_only}: {error}"
            );
        }
    }
}
