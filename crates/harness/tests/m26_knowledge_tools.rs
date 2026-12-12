//! Agent-callable memory, dream and skill tools.

use harness::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
    ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::board::Board;
use harness::controller::Controller;
use harness::dream::{self, DreamOptions};
use harness::extension_catalog::{ExtensionKind, ExtensionManager, ExtensionStatus};
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::memory_graph::{
    MemoryEntry, MemoryEvidence, MemoryFilter, MemoryGraphStore, MemoryKind, MemoryScope,
    MemoryStatus,
};
use harness::server::Api;
use harness::tools::{arg_str, args, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::Arc;

fn context<'a>(repo: &DisposableRepo, services: ToolServices<'a>) -> ToolContext<'a> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services,
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

fn entry(title: &str, body: &str) -> MemoryEntry {
    let now = chrono::Utc::now();
    MemoryEntry {
        id: String::new(),
        title: title.to_string(),
        body: body.to_string(),
        kind: MemoryKind::Fact,
        scope: MemoryScope::Global,
        tags: vec!["release".to_string()],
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

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn tool_names_include_knowledge_tools() {
    let registry = ToolRegistry::builtins();
    let names = registry.names();
    for name in [
        "memory",
        "dream",
        "skill_manage",
        "skills_list",
        "skill_view",
    ] {
        assert!(names.contains(&name), "missing {name}");
    }
}

#[test]
fn memory_tool_adds_patches_and_removes_entries() {
    let repo = DisposableRepo::new("m26-memory-tool");
    let store = Arc::new(MemoryGraphStore::open_in_memory().unwrap());
    let ctx = context(
        &repo,
        ToolServices {
            memory: Some(store.clone()),
            ..ToolServices::default()
        },
    );
    let registry = ToolRegistry::builtins();
    let result = registry
        .call(
            "memory",
            &json!({
                "target": "memory",
                "operations": [
                    {"action":"add","content":"deploy needs a canary","kind":"fact","tags":["ops"]},
                    {"action":"patch","old_text":"canary","content":"canary with rollback"}
                ]
            }),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Offline,
            },
        )
        .unwrap();
    let summary = parsed(&result.output);
    assert_eq!(summary["added"].as_array().unwrap().len(), 1);
    assert_eq!(summary["patched"].as_array().unwrap().len(), 1);
    let entries = store.list(&MemoryFilter::default()).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].body.contains("canary with rollback"));

    let result = registry
        .call(
            "memory",
            &json!({
                "target": "memory",
                "operations": [{"action":"remove","old_text":"rollback"}]
            }),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Offline,
            },
        )
        .unwrap();
    assert_eq!(
        parsed(&result.output)["removed"].as_array().unwrap().len(),
        1
    );
    assert!(store.list(&MemoryFilter::default()).unwrap().is_empty());
}

#[test]
fn memory_tool_rejects_invisible_text_and_ambiguous_patches() {
    let repo = DisposableRepo::new("m26-memory-scan");
    let store = Arc::new(MemoryGraphStore::open_in_memory().unwrap());
    let ctx = context(
        &repo,
        ToolServices {
            memory: Some(store),
            ..ToolServices::default()
        },
    );
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    };
    assert!(registry
        .call(
            "memory",
            &json!({"target":"memory","operations":[{"action":"add","content":"hidden\u{200b}text"}]}),
            &ctx,
            &egress
        )
        .is_err());
    assert!(registry
        .call(
            "memory",
            &json!({"target":"memory","operations":[{"action":"add","content":"same value"}]}),
            &ctx,
            &egress
        )
        .is_ok());
    assert!(registry
        .call(
            "memory",
            &json!({"target":"memory","operations":[{"action":"patch","old_text":"missing","content":"x"}]}),
            &ctx,
            &egress
        )
        .is_err());
}

#[test]
fn memory_batch_validates_every_operation_before_committing() {
    let repo = DisposableRepo::new("m26-memory-atomic");
    let store = Arc::new(MemoryGraphStore::open_in_memory().unwrap());
    let ctx = context(
        &repo,
        ToolServices {
            memory: Some(store.clone()),
            ..ToolServices::default()
        },
    );
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    };
    let err = registry
        .call(
            "memory",
            &json!({"target":"memory","operations":[
                {"action":"add","content":"a valid first fact"},
                {"action":"patch","old_text":"valid","content":"hidden\u{200b}replacement"}
            ]}),
            &ctx,
            &egress,
        )
        .unwrap_err();
    assert!(err.to_string().contains("invisible"), "{err}");
    assert!(
        store.list(&MemoryFilter::default()).unwrap().is_empty(),
        "an invalid later operation must not leave the earlier add committed"
    );
}

#[test]
fn memory_batch_reports_committed_ids_when_a_later_operation_fails() {
    let repo = DisposableRepo::new("m26-memory-partial");
    let store = Arc::new(MemoryGraphStore::open_in_memory().unwrap());
    let ctx = context(
        &repo,
        ToolServices {
            memory: Some(store.clone()),
            ..ToolServices::default()
        },
    );
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    };
    let err = registry
        .call(
            "memory",
            &json!({"target":"memory","operations":[
                {"action":"add","content":"unique batch marker text"},
                {"action":"remove","old_text":"absent-marker-text"}
            ]}),
            &ctx,
            &egress,
        )
        .unwrap_err();
    let entries = store.list(&MemoryFilter::default()).unwrap();
    assert_eq!(entries.len(), 1, "the add committed before the failure");
    let message = err.to_string();
    assert!(
        message.contains(&entries[0].id),
        "the failure must name the committed entry: {message}"
    );
    assert!(
        message.contains("committed before the failure"),
        "{message}"
    );
}

#[test]
fn agent_loop_can_call_the_memory_tool() {
    let repo = DisposableRepo::new("m26-loop-memory");
    let store = Arc::new(MemoryGraphStore::open_in_memory().unwrap());
    let ctx = context(
        &repo,
        ToolServices {
            memory: Some(store.clone()),
            ..ToolServices::default()
        },
    );
    let model = ScriptedModel::new(vec![
        ModelResponse::ToolCalls(vec![ToolCall {
            id: "c1".to_string(),
            name: "memory".to_string(),
            arguments: args(&[
                ("target", arg_str("memory")),
                (
                    "operations",
                    json!([{"action":"add","content":"loop wrote this"}]),
                ),
            ]),
        }]),
        ModelResponse::Text("done".to_string()),
    ]);
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    );
    loop_
        .run_with(
            "remember the loop",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions::default(),
        )
        .unwrap();
    let entries = store.list(&MemoryFilter::default()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].body, "loop wrote this");
}

struct RecordingModel {
    seen: Arc<std::sync::Mutex<Vec<Vec<ModelMessage>>>>,
    replies: std::sync::Mutex<VecDeque<ModelResponse>>,
}

impl ModelAdapter for RecordingModel {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Scripted
    }
    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        self.seen.lock().unwrap().push(messages.to_vec());
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(AgentError::ScriptExhausted)
    }
}

#[test]
fn system_prompt_teaches_memory_and_skill_tools() {
    let repo = DisposableRepo::new("m26-prompt");
    let ctx = context(
        &repo,
        ToolServices {
            memory: Some(Arc::new(MemoryGraphStore::open_in_memory().unwrap())),
            extensions: Some(Arc::new(ExtensionManager::open_in_memory().unwrap())),
            ..ToolServices::default()
        },
    );
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let model = RecordingModel {
        seen: seen.clone(),
        replies: std::sync::Mutex::new(VecDeque::from(vec![ModelResponse::Text("done".into())])),
    };
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    );
    loop_
        .run_with(
            "goal",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions::default(),
        )
        .unwrap();
    let calls = seen.lock().unwrap();
    let system = calls[0]
        .iter()
        .find_map(|message| match message {
            ModelMessage::System(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap();
    assert!(system.contains("`memory` tool"), "{system}");
    assert!(system.contains("`dream`"), "{system}");
    assert!(system.contains("`skill_manage`"), "{system}");
    assert!(system.contains("operator must trust"), "{system}");
}

#[test]
fn dream_previews_then_applies_with_preimages_and_restore() {
    let store = Arc::new(MemoryGraphStore::open_in_memory().unwrap());
    store
        .upsert(&entry(
            "Canary release",
            "release with canary and rollback plan",
        ))
        .unwrap();
    store
        .upsert(&entry(
            "Canary checks",
            "watch canary error rate before release",
        ))
        .unwrap();
    let options = DreamOptions {
        limit: 20,
        min_score: 0.5,
        min_recall: 2,
        ..DreamOptions::default()
    };
    let preview = dream::sweep(&store, &options).unwrap();
    assert!(!preview.applied);
    assert!(!preview.proposals.is_empty());
    assert!(preview.created.is_empty());
    assert_eq!(store.list(&MemoryFilter::default()).unwrap().len(), 2);

    let applied = dream::sweep(
        &store,
        &DreamOptions {
            apply: true,
            ..options
        },
    )
    .unwrap();
    assert!(applied.applied);
    assert_eq!(applied.created.len(), 1);
    assert_eq!(applied.preimages.len(), 2);
    let graph = store
        .graph(&MemoryFilter {
            include_inactive: true,
            limit: 0,
            ..MemoryFilter::default()
        })
        .unwrap();
    assert!(graph
        .nodes
        .iter()
        .any(|node| node.status == MemoryStatus::Superseded));
    assert!(graph
        .edges
        .iter()
        .any(|edge| edge.note == "dream consolidation"));
    let runs = store.dreams(0).unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().any(|run| run.applied));

    // Operator restore uses the exact preimages.
    for preimage in &applied.preimages {
        store.upsert(preimage).unwrap();
    }
    for created in &applied.created {
        store.retract(created).unwrap();
    }
    let active = store.list(&MemoryFilter::default()).unwrap();
    assert_eq!(active.len(), 2);
}

#[test]
fn skill_manage_creates_proposes_patches_and_deletes() {
    let repo = DisposableRepo::new("m26-skill-tool");
    let manager = Arc::new(ExtensionManager::open_in_memory().unwrap());
    let ctx = context(
        &repo,
        ToolServices {
            extensions: Some(manager.clone()),
            project: Some("demo".to_string()),
            ..ToolServices::default()
        },
    );
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    };
    let skill = "---\nname: release-check\ndescription: Check a release before merge\n---\n# When to Use\nUse before merging.\n";
    let result = registry
        .call(
            "skill_manage",
            &json!({"action":"create","name":"release-check","content":skill,"scope":"project"}),
            &ctx,
            &egress,
        )
        .unwrap();
    let created = parsed(&result.output);
    assert_eq!(created["trusted"], false);
    assert!(created["note"].as_str().unwrap().contains("operator"));
    let records = manager
        .list(Some("demo"), Some(ExtensionKind::Skill))
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].status, ExtensionStatus::Available);

    assert!(registry
        .call(
            "skill_manage",
            &json!({"action":"create","name":"bad","content":"no frontmatter"}),
            &ctx,
            &egress
        )
        .is_err());

    registry
        .call(
            "skill_manage",
            &json!({"action":"patch","name":"release-check","old_string":"before merging","new_string":"before a release","scope":"project"}),
            &ctx,
            &egress,
        )
        .unwrap();
    let viewed = registry
        .call(
            "skill_view",
            &json!({"name":"release-check","scope":"project"}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert!(parsed(&viewed.output)["instructions"]
        .as_str()
        .unwrap()
        .contains("before a release"));

    let listed = registry
        .call("skills_list", &json!({}), &ctx, &egress)
        .unwrap();
    assert_eq!(parsed(&listed.output).as_array().unwrap().len(), 1);

    registry
        .call(
            "skill_manage",
            &json!({"action":"delete","name":"release-check","scope":"project"}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert!(manager
        .list(Some("demo"), Some(ExtensionKind::Skill))
        .unwrap()
        .is_empty());
}

#[test]
fn dream_endpoints_expose_runs_and_restore() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m26-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    controller
        .memory
        .upsert(&entry("A", "alpha beta release"))
        .unwrap();
    controller
        .memory
        .upsert(&entry("B", "alpha gamma release"))
        .unwrap();
    let applied = dream::sweep(
        &controller.memory,
        &DreamOptions {
            min_score: 0.5,
            apply: true,
            ..DreamOptions::default()
        },
    )
    .unwrap();
    assert_eq!(applied.created.len(), 1);
    let (status, body) = api.handle("GET", "/api/memory/dreams?limit=10", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 1);
    let run_id = applied.run_id;
    let (status, body) = api.handle("POST", &format!("/api/memory/dreams/{run_id}/restore"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["restored"], 2);
}
