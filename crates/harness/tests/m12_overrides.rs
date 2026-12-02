//! Per-task execution overrides may only tighten agent authority.

use harness::agents::{AgentDefinition, AgentScope};
use harness::controller::Controller;
use harness::overrides::{ExecutionOverride, OverrideError, OverrideStore};
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

fn agent() -> AgentDefinition {
    AgentDefinition {
        name: "coder".to_string(),
        soul_md: "Careful coder.".to_string(),
        system_prompt: "Use tools.".to_string(),
        model: "default-model".to_string(),
        tool_allow: vec!["read".to_string(), "grep".to_string()],
        scope: AgentScope::Global,
    }
}

#[test]
fn overrides_pin_model_narrow_tools_and_reject_widening() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m12-overrides-{}.db", Uuid::new_v4()));
    let baseline = agent();
    {
        let store = OverrideStore::open(&path).unwrap();
        let proposed = ExecutionOverride {
            card_id: "card-1".to_string(),
            model: Some("pinned-model".to_string()),
            provider: Some("local".to_string()),
            skills: vec!["review".to_string()],
            tool_allow: Some(vec!["read".to_string()]),
            credential_scope: Some("publisher-narrow".to_string()),
            worktree: false,
            auto_run: false,
            plan_mode: None,
            auto_max_attempts: 3,
            base_branch: None,
            revision: 0,
        };
        let saved = store.set(&proposed, 0, &baseline).unwrap();
        assert_eq!(saved.revision, 1);
        let effective = store.apply("card-1", &baseline).unwrap();
        assert_eq!(effective.model, "pinned-model");
        assert_eq!(effective.tool_allow, vec!["read".to_string()]);

        let widened = ExecutionOverride {
            tool_allow: Some(vec!["shell".to_string()]),
            ..proposed.clone()
        };
        assert!(matches!(
            store.set(&widened, 1, &baseline),
            Err(OverrideError::Widening(_))
        ));
        assert!(
            store.set(&proposed, 0, &baseline).is_err(),
            "stale revision"
        );
    }
    {
        let reopened = OverrideStore::open(&path).unwrap();
        assert_eq!(
            reopened.get("card-1").unwrap().unwrap().credential_scope,
            Some("publisher-narrow".to_string())
        );
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn execution_override_is_exposed_through_the_api() {
    let controller = Arc::new(Controller::open(&Controller::scratch("m12-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let (status, body) = api.handle("GET", "/api/cards/card-1/execution", "");
    assert_eq!(status, 200);
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["revision"], 0);

    let payload = json!({
        "model": "pinned", "provider": "local", "skills": ["review"],
        "credential_scope": "narrow", "revision": 0
    });
    let (status, body) = api.handle("PUT", "/api/cards/card-1/execution", &payload.to_string());
    assert_eq!(status, 200, "{body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["revision"], 1);
    assert_eq!(parsed["model"], "pinned");
}
