//! Roles and masking for the controller-state read tools of t_ae5abd2c.
//! Each tool answers from recorded state only and never returns a secret
//! value; profile gates refuse classic-memory recall in event-log mode.

use harness::agents::{AgentDefinition, AgentScope};
use harness::controller::Controller;
use harness::memory_graph::{MemoryEntry, MemoryEvidence, MemoryKind, MemoryScope, MemoryStatus};
use harness::profiles::{MemoryMode, Profile, ProfileConfig};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::state_tools;
use harness::tool_permissions::{PermissionSet, ToolPermission};
use harness::tools::{ToolContext, ToolServices};
use harness::workspace::Workspace;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

fn fixture(label: &str) -> (Controller, String) {
    let controller = Controller::open_fixture(&Controller::scratch(label), 1).unwrap();
    let project = controller.board.create_project("Main").unwrap().id;
    (controller, project)
}

fn context<'a>(controller: &'a Controller, project: &'a str, owner: &str) -> ToolContext<'a> {
    ToolContext {
        root: PathBuf::from("/arboretum/state-tools-unused"),
        workspace: Arc::new(Workspace::new(PathBuf::from(
            "/arboretum/state-tools-unused",
        ))),
        card_id: "card-test".to_string(),
        owner: owner.to_string(),
        services: ToolServices {
            platform: harness::platform::PlatformCapabilities::default(),
            project: Some(project.to_string()),
            providers: Some(&controller.providers),
            concurrency: Some(controller.gate.clone()),
            memory: Some(controller.memory.clone()),
            ..ToolServices::default()
        },
        board: Some(controller.board.clone()),
        journal: None,
    }
}

fn parsed(result: harness::tools::ToolResult) -> Value {
    serde_json::from_str(&result.output).expect("valid JSON output")
}

fn agent(name: &str, scope: AgentScope) -> AgentDefinition {
    AgentDefinition {
        name: name.to_string(),
        scope,
        soul_md: "soul".to_string(),
        system_prompt: "prompt".to_string(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: Vec::new(),
    }
}

#[test]
fn agents_list_summarizes_and_masks() {
    let (controller, project) = fixture("state-agents-list");
    let ctx = context(&controller, &project, "orchestrator");
    controller
        .create_named_agent(&agent("reviewer", AgentScope::Project(project.clone())))
        .unwrap();
    let out = parsed(state_tools::agents_list(&controller, &json!({}), &ctx).unwrap());
    let agents = out["agents"].as_array().unwrap();
    let orchestrator = agents
        .iter()
        .find(|row| row["name"] == "orchestrator")
        .expect("orchestrator listed");
    assert_eq!(orchestrator["scope"], "global");
    assert_eq!(orchestrator["permissions"]["saved"], false);
    assert_eq!(orchestrator["permissions"]["default"], "deny");
    assert!(orchestrator["permissions"]["note"]
        .as_str()
        .unwrap()
        .contains("deny-all"));
    let reviewer = agents
        .iter()
        .find(|row| row["name"] == "reviewer")
        .expect("project agent listed");
    assert_eq!(reviewer["scope"], "project");
    assert!(reviewer["tool_allow"].as_array().unwrap().is_empty());
    // The listing never carries prompts or secrets, only the summary fields.
    assert!(reviewer.get("system_prompt").is_none());
    assert!(reviewer.get("soul_md").is_none());
    assert!(reviewer["in_use_by"]["profiles"]
        .as_array()
        .unwrap()
        .is_empty());
    // Arguments are rejected, not ignored.
    assert!(state_tools::agents_list(&controller, &json!({"all": true}), &ctx).is_err());
}

#[test]
fn agent_show_returns_definition_and_caps_long_prompts() {
    let (controller, project) = fixture("state-agent-show");
    let ctx = context(&controller, &project, "orchestrator");
    let mut definition = agent("reviewer", AgentScope::Project(project.clone()));
    definition.system_prompt = "x".repeat(20_000);
    controller.create_named_agent(&definition).unwrap();
    let out =
        parsed(state_tools::agent_show(&controller, &json!({"name": "reviewer"}), &ctx).unwrap());
    assert_eq!(out["name"], "reviewer");
    assert_eq!(out["scope"], "project");
    assert!(out["system_prompt"]
        .as_str()
        .unwrap()
        .contains("[truncated"));
    assert!(
        out["permissions"]["saved"] == Value::Bool(false)
            || out["permissions"].get("note").is_some()
    );
    // A saved policy is shown in full.
    controller
        .permissions
        .set(
            "reviewer",
            &PermissionSet {
                default: ToolPermission::Ask,
                rules: vec![harness::tool_permissions::ToolRule::legacy(
                    "managed_shell",
                    ToolPermission::Deny,
                )],
                order: None,
            },
        )
        .unwrap();
    let out =
        parsed(state_tools::agent_show(&controller, &json!({"name": "reviewer"}), &ctx).unwrap());
    assert_eq!(out["permissions"]["saved"], true);
    assert_eq!(out["permissions"]["policy"]["default"], "ask");
    assert!(state_tools::agent_show(&controller, &json!({"name": "ghost"}), &ctx).is_err());
    assert!(state_tools::agent_show(&controller, &json!({}), &ctx).is_err());
}

#[test]
fn agent_show_redacts_secret_looking_prompt_values() {
    let (controller, project) = fixture("state-agent-show-redact");
    let ctx = context(&controller, &project, "orchestrator");
    let mut definition = agent("helper", AgentScope::Project(project.clone()));
    definition.system_prompt =
        "Check the deploy token Bearer sk-fixture-secret-value-123456 before shipping.".into();
    definition.soul_md = "api_key: fixture-soul-secret-789 stays out of chat".into();
    controller.create_named_agent(&definition).unwrap();
    let out =
        parsed(state_tools::agent_show(&controller, &json!({"name": "helper"}), &ctx).unwrap());
    // The module promises no output carries a secret value: credential-like
    // text inside stored prompts is redacted, not shown.
    let prompt = out["system_prompt"].as_str().unwrap();
    assert!(
        !prompt.contains("sk-fixture-secret-value-123456"),
        "secret leaked into system_prompt: {prompt}"
    );
    assert!(
        prompt.contains("[redacted]"),
        "secret not redacted: {prompt}"
    );
    let soul = out["soul_md"].as_str().unwrap();
    assert!(
        !soul.contains("fixture-soul-secret-789"),
        "secret leaked into soul_md: {soul}"
    );
    assert!(soul.contains("[redacted]"), "secret not redacted: {soul}");
    // The stored definition keeps its real text.
    let stored = controller
        .agents
        .resolve("helper", &project)
        .unwrap()
        .unwrap();
    assert!(stored
        .system_prompt
        .contains("sk-fixture-secret-value-123456"));
}

#[test]
fn agent_show_reports_profiles_using_it() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("state-agent-in-use"), 1).unwrap());
    let project = controller.board.create_project("Main").unwrap().id;
    let api = Api::new(controller.clone());
    let ctx = context(&controller, &project, "orchestrator");
    controller
        .create_named_agent(&agent("reviewer", AgentScope::Project(project.clone())))
        .unwrap();
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{project}/profiles"),
        &json!({"name": "Reviewer", "agent": "reviewer"}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let out =
        parsed(state_tools::agent_show(&controller, &json!({"name": "reviewer"}), &ctx).unwrap());
    let users: Vec<String> = out["in_use_by"]["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect();
    assert!(!users.is_empty(), "profile binding missing: {users:?}");
}

#[test]
fn tool_catalog_inventories_and_marks_visibility() {
    let (controller, project) = fixture("state-tool-catalog");
    let ctx = context(&controller, &project, "orchestrator");
    let out = parsed(state_tools::tool_catalog(&controller, &json!({}), &ctx, &[]).unwrap());
    let tools = out["tools"].as_array().unwrap();
    let read = tools
        .iter()
        .find(|row| row["name"] == "read")
        .expect("builtin listed");
    assert_eq!(read["source"], "builtin");
    assert!(read["purpose"].as_str().unwrap().len() > 20);
    assert_eq!(read["visible_to_current_agent"], true);
    for tool in [
        "agent_edit",
        "agent_delete",
        "skill_add",
        "skill_create",
        "skill_import",
        "skill_remove",
    ] {
        assert!(
            tools.iter().any(|row| row["name"] == tool),
            "{tool} missing from the catalog"
        );
    }
    // A narrowed allow list hides everything else from the current agent.
    let out = parsed(
        state_tools::tool_catalog(&controller, &json!({}), &ctx, &["read".to_string()]).unwrap(),
    );
    let tools = out["tools"].as_array().unwrap();
    for row in tools {
        let visible = row["visible_to_current_agent"].as_bool().unwrap();
        if row["name"] == "read" {
            assert!(visible);
        } else {
            assert!(
                !visible,
                "{} visible under a read-only allow list",
                row["name"]
            );
        }
    }
}

#[test]
fn settings_show_is_read_only() {
    let (controller, project) = fixture("state-settings");
    let ctx = context(&controller, &project, "orchestrator");
    let out = parsed(state_tools::settings_show(&json!({}), &ctx, None).unwrap());
    assert_eq!(out["settings"]["plan_mode"], false);
    assert_eq!(out["settings"]["offline"], false);
    assert!(state_tools::settings_show(&json!({"plan_mode": true}), &ctx, None).is_err());
    // Without a project scope the tool refuses instead of guessing.
    let mut bare = context(&controller, &project, "orchestrator");
    bare.services.project = None;
    assert!(state_tools::settings_show(&json!({}), &bare, None).is_err());
}

#[test]
fn settings_show_reports_the_run_budget_fields() {
    let (controller, project) = fixture("state-settings-budget");
    let ctx = context(&controller, &project, "orchestrator");
    // Auto-dispatch and the turn limit are always present; unset minute
    // and cost limits read as null instead of vanishing.
    let out = parsed(state_tools::settings_show(&json!({}), &ctx, None).unwrap());
    assert!(out["settings"]["auto_dispatch"].is_boolean());
    assert!(out["settings"]["max_turns"].is_number());
    assert!(out["settings"]["max_minutes"].is_null());
    assert!(out["settings"]["max_cost_usd"].is_null());
    // A saved limit is reported as saved.
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.max_minutes = Some(30);
    settings.max_cost_usd = Some(2.5);
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let out = parsed(state_tools::settings_show(&json!({}), &ctx, None).unwrap());
    assert_eq!(out["settings"]["max_minutes"], 30);
    assert_eq!(out["settings"]["max_cost_usd"], 2.5);
}

#[test]
fn profiles_list_and_show_never_return_secret_values() {
    let (controller, project) = fixture("state-profiles");
    let ctx = context(&controller, &project, "orchestrator");
    let secret = controller.secrets.encrypt("super-secret-value").unwrap();
    let provider = harness::provider_config::ProviderConfig {
        id: "prv-secret".into(),
        name: "Secret provider".into(),
        kind: ProviderKind::Local,
        model: "m1".into(),
        endpoint: None,
        auth: AuthSource::Inline { secret },
        protocol: ProviderProtocol::OpenAI,
        models: vec!["m1".into(), "capability:image_generate".into()],
        model_source: None,
        context_windows: Default::default(),
        modalities: Default::default(),
        models_dev_provider: None,
        enabled: true,
        headers: Default::default(),
        request_timeout_secs: None,
        max_retries: None,
        retry_base_delay_ms: None,
        reasoning_effort: Default::default(),
        tls_skip_verify: false,
    };
    controller.providers.upsert(&provider).unwrap();
    let out = parsed(state_tools::profiles_list(&controller, &json!({}), &ctx).unwrap());
    let profiles = out["profiles"].as_array().unwrap();
    assert!(profiles.iter().any(|row| row["id"] == "general"));
    let general = profiles.iter().find(|row| row["id"] == "general").unwrap();
    assert!(general["permissions"]["default"].is_string());
    let out =
        parsed(state_tools::profile_show(&controller, &json!({"id": "general"}), &ctx).unwrap());
    assert_eq!(out["id"], "general");
    assert!(out["config"]["secret_refs"].as_array().unwrap().is_empty());
    // providers_list masks the inline credential and drops capability markers.
    let out = parsed(state_tools::providers_list(&json!({}), &ctx).unwrap());
    let text = out.to_string();
    assert!(
        !text.contains("super-secret-value"),
        "secret leaked: {text}"
    );
    let providers = out["providers"].as_array().unwrap();
    let provider = providers
        .iter()
        .find(|row| row["id"] == "prv-secret")
        .unwrap();
    assert_eq!(provider["auth"]["type"], "inline");
    assert_eq!(provider["kind"], "local");
    assert_eq!(provider["models"], json!(["m1"]));
    assert!(state_tools::providers_list(&json!({"all": true}), &ctx).is_err());
}

#[test]
fn permissions_show_masks_proposals_and_reflects_saved_policy() {
    let (controller, project) = fixture("state-permissions");
    let ctx = context(&controller, &project, "orchestrator");
    let out = parsed(state_tools::permissions_show(&controller, &json!({}), &ctx).unwrap());
    assert_eq!(out["agent"], "orchestrator");
    assert_eq!(out["policy"]["saved"], false);
    assert!(out["pending_approvals"].as_array().unwrap().is_empty());
    controller
        .permissions
        .set(
            "orchestrator",
            &PermissionSet {
                default: ToolPermission::Allow,
                rules: vec![harness::tool_permissions::ToolRule::legacy(
                    "managed_shell",
                    ToolPermission::Ask,
                )],
                order: None,
            },
        )
        .unwrap();
    let out = parsed(
        state_tools::permissions_show(&controller, &json!({"agent": "orchestrator"}), &ctx)
            .unwrap(),
    );
    assert_eq!(out["policy"]["saved"], true);
    assert_eq!(out["policy"]["policy"]["default"], "allow");
    assert_eq!(
        out["policy"]["policy"]["rules"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn usage_and_recipes_lists_answer_from_recorded_state() {
    let (controller, project) = fixture("state-usage-recipes");
    let ctx = context(&controller, &project, "orchestrator");
    let out = parsed(state_tools::usage_show(&controller, &json!({}), &ctx).unwrap());
    assert!(out["limits"].is_object());
    assert!(out["spend"]["known_usd"].as_f64().unwrap() < 1.0);
    assert!(out["daily_spend"].is_object());
    let out = parsed(state_tools::recipes_list(&controller, &json!({}), &ctx).unwrap());
    let recipes = out["recipes"].as_array().unwrap();
    assert!(recipes.iter().any(|row| row["name"] == "apt-upgrade"));
    assert!(state_tools::usage_show(&controller, &json!({"project": "x"}), &ctx).is_err());
}

#[test]
fn provider_test_reuses_the_probe_and_never_returns_credentials() {
    let (controller, _project) = fixture("state-provider-test");
    // Unknown provider fails cleanly.
    assert!(state_tools::provider_test(&controller, &json!({"provider_id": "ghost"})).is_err());
    assert!(state_tools::provider_test(&controller, &json!({})).is_err());
    // A real models request against a local mock endpoint.
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let _ = request.respond(tiny_http::Response::from_string(
                r#"{"data":[{"id":"test-model"}]}"#,
            ));
        }
    });
    let secret = controller.secrets.encrypt("sk-live-hidden").unwrap();
    let provider = harness::provider_config::ProviderConfig {
        id: "prv-live".into(),
        name: "Live mock".into(),
        kind: ProviderKind::Hosted,
        model: "test-model".into(),
        endpoint: Some(base),
        auth: AuthSource::Inline { secret },
        protocol: ProviderProtocol::OpenAI,
        models: Vec::new(),
        model_source: None,
        context_windows: Default::default(),
        modalities: Default::default(),
        models_dev_provider: None,
        enabled: true,
        headers: Default::default(),
        request_timeout_secs: None,
        max_retries: None,
        retry_base_delay_ms: None,
        reasoning_effort: Default::default(),
        tls_skip_verify: false,
    };
    controller.providers.upsert(&provider).unwrap();
    let out = parsed(
        state_tools::provider_test(&controller, &json!({"provider_id": "prv-live"})).unwrap(),
    );
    assert_eq!(out["ok"], true);
    assert_eq!(out["models"], json!(["test-model"]));
    assert!(!out.to_string().contains("sk-live-hidden"));
}

#[test]
fn card_transcript_read_pages_and_caps() {
    let (controller, project) = fixture("state-transcript");
    let ctx = context(&controller, &project, "orchestrator");
    let card = controller
        .board
        .create_card(&project, "Card", "Body", 2, &[])
        .unwrap();
    let session = controller
        .sessions
        .create("worker", &project, "Do the work")
        .unwrap();
    controller
        .sessions
        .link_card(&card.id, &session.id)
        .unwrap();
    for index in 0..5 {
        controller
            .sessions
            .append(&session.id, "user", &format!("entry {index}"))
            .unwrap();
    }
    controller
        .sessions
        .append(&session.id, "assistant", &"y".repeat(9_000))
        .unwrap();
    let out = parsed(
        state_tools::card_transcript_read(
            &controller,
            &json!({"card_id": card.id, "limit": 3}),
            &ctx,
        )
        .unwrap(),
    );
    assert_eq!(out["total_entries"], 6);
    assert_eq!(out["entries"].as_array().unwrap().len(), 3);
    assert!(out["next_offset"].as_u64().unwrap() == 3);
    let last = parsed(
        state_tools::card_transcript_read(
            &controller,
            &json!({"card_id": card.id, "offset": 5, "limit": 3}),
            &ctx,
        )
        .unwrap(),
    );
    let text = last["entries"][0]["text"].as_str().unwrap();
    assert!(text.contains("[truncated"), "long entry not capped");
    assert!(last["next_offset"].is_null());
    // A session from another card is refused.
    let other = controller
        .sessions
        .create("worker", &project, "Other")
        .unwrap();
    let refused = state_tools::card_transcript_read(
        &controller,
        &json!({"card_id": card.id, "session_id": other.id}),
        &ctx,
    );
    assert!(refused.is_err());
    // A card without runs says so.
    let empty = controller
        .board
        .create_card(&project, "Empty", "Body", 2, &[])
        .unwrap();
    assert!(
        state_tools::card_transcript_read(&controller, &json!({"card_id": empty.id}), &ctx)
            .is_err()
    );
}

#[test]
fn card_transcript_read_refuses_a_card_from_another_project() {
    let (controller, project) = fixture("state-transcript-scope");
    let other_project = controller.board.create_project("Other").unwrap().id;
    let foreign = controller
        .board
        .create_card(&other_project, "Foreign", "Body", 2, &[])
        .unwrap();
    let session = controller
        .sessions
        .create("worker", &other_project, "Do the work")
        .unwrap();
    controller
        .sessions
        .link_card(&foreign.id, &session.id)
        .unwrap();
    controller
        .sessions
        .append(&session.id, "user", "recorded in another project")
        .unwrap();
    // A chat scoped to `project` must not read another project's recorded
    // run, even when the card id exists and has entries.
    let ctx = context(&controller, &project, "orchestrator");
    let refused =
        state_tools::card_transcript_read(&controller, &json!({"card_id": foreign.id}), &ctx);
    assert!(refused.is_err(), "cross-project read must be refused");
    // Without a project scope the tool fails closed like the other state
    // tools.
    let mut bare = context(&controller, &project, "orchestrator");
    bare.services.project = None;
    assert!(
        state_tools::card_transcript_read(&controller, &json!({"card_id": foreign.id}), &bare)
            .is_err()
    );
}

fn memory_entry(title: &str, body: &str, scope: MemoryScope) -> MemoryEntry {
    let now = chrono::Utc::now();
    MemoryEntry {
        id: String::new(),
        title: title.to_string(),
        body: body.to_string(),
        kind: MemoryKind::Fact,
        scope,
        tags: vec!["test".to_string()],
        source: "session:test".to_string(),
        evidence: vec![MemoryEvidence {
            quote: body.chars().take(200).collect(),
            source: "msg:1".to_string(),
        }],
        salience: 0.9,
        confidence: 0.9,
        status: MemoryStatus::Active,
        superseded_by: None,
        pinned: false,
        access_count: 0,
        created_at: now,
        updated_at: now,
        last_accessed: None,
    }
}

#[test]
fn memory_search_recalls_bounded_hits_and_respects_memory_mode() {
    let (controller, project) = fixture("state-memory");
    let ctx = context(&controller, &project, "orchestrator");
    controller
        .memory
        .upsert(&memory_entry(
            "Deploy habit",
            "Deploy on Tuesdays only",
            MemoryScope::Project {
                id: project.clone(),
            },
        ))
        .unwrap();
    controller
        .memory
        .upsert(&memory_entry(
            "Global habit",
            "Prefer pnpm over npm",
            MemoryScope::Global,
        ))
        .unwrap();
    let out = parsed(state_tools::memory_search(&json!({"query": "deploy"}), &ctx).unwrap());
    let hits = out["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "project scope must not recall global memory");
    assert_eq!(hits[0]["title"], "Deploy habit");
    // Bounded bodies: no evidence duplication, no unbounded text.
    assert!(hits[0].get("evidence").is_none());
    controller
        .memory
        .upsert(&memory_entry(
            "Long note",
            &"z".repeat(1_900),
            MemoryScope::Project {
                id: project.clone(),
            },
        ))
        .unwrap();
    let out = parsed(state_tools::memory_search(&json!({"query": "long note"}), &ctx).unwrap());
    let hits = out["hits"].as_array().unwrap();
    assert!(hits[0]["body"].as_str().unwrap().contains("[truncated"));
    // The user scope recalls global memory.
    let out = parsed(
        state_tools::memory_search(&json!({"query": "pnpm", "scope": "user"}), &ctx).unwrap(),
    );
    assert_eq!(out["hits"].as_array().unwrap().len(), 1);
    // Event-log profiles lose classic recall (role gate).
    let mut event_ctx = context(&controller, &project, "orchestrator");
    let mut config = ProfileConfig::default();
    config.name = "Event".into();
    config.memory_mode = MemoryMode::EventLog;
    event_ctx.services.profile = Some(Arc::new(Profile {
        id: "event".into(),
        project_id: project.clone(),
        archived: false,
        config,
    }));
    assert!(state_tools::memory_search(&json!({"query": "deploy"}), &event_ctx).is_err());
    // No store: refuse instead of guessing.
    let mut bare = context(&controller, &project, "orchestrator");
    bare.services.memory = None;
    assert!(state_tools::memory_search(&json!({"query": "deploy"}), &bare).is_err());
    assert!(state_tools::memory_search(&json!({}), &ctx).is_err());
}

#[test]
fn state_tools_reports_deny_default_for_unsaved_agent_fixes_scope_and_lists_transcript_sessions() {
    let (controller, project) = fixture("state-task14");
    let ctx = context(&controller, &project, "orchestrator");

    // 1. Unsaved agent reports deny default across agents_list, agent_show, and permissions_show.
    controller
        .create_named_agent(&agent("proj_only", AgentScope::Project(project.clone())))
        .unwrap();
    let list = parsed(state_tools::agents_list(&controller, &json!({}), &ctx).unwrap());
    let row = list["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "proj_only")
        .unwrap();
    assert_eq!(row["permissions"]["saved"], false);
    assert_eq!(row["permissions"]["default"], "deny");

    let shown =
        parsed(state_tools::agent_show(&controller, &json!({"name": "proj_only"}), &ctx).unwrap());
    assert_eq!(shown["permissions"]["saved"], false);
    assert_eq!(shown["permissions"]["default"], "deny");

    let perms = parsed(
        state_tools::permissions_show(&controller, &json!({"agent": "proj_only"}), &ctx).unwrap(),
    );
    assert_eq!(perms["policy"]["saved"], false);
    assert_eq!(perms["policy"]["default"], "deny");

    // 2. agent_show filters strictly by scope and supports non-orchestrator global agents.
    controller
        .agents
        .upsert_global(&agent("shared_global", AgentScope::Global))
        .unwrap();
    let mut shadow = agent("shared_global", AgentScope::Project(project.clone()));
    shadow.system_prompt = "project override".into();
    controller.agents.upsert(&shadow).unwrap();

    controller
        .agents
        .upsert_global(&agent("only_global", AgentScope::Global))
        .unwrap();
    assert!(state_tools::agent_show(
        &controller,
        &json!({"name": "only_global", "scope": "project"}),
        &ctx
    )
    .is_err());
    assert!(state_tools::agent_show(
        &controller,
        &json!({"name": "orchestrator", "scope": "project"}),
        &ctx
    )
    .is_err());
    assert!(state_tools::agent_show(
        &controller,
        &json!({"name": "proj_only", "scope": "global"}),
        &ctx
    )
    .is_err());
    let global_only = parsed(
        state_tools::agent_show(
            &controller,
            &json!({"name": "only_global", "scope": "global"}),
            &ctx,
        )
        .unwrap(),
    );
    assert_eq!(global_only["scope"], "global");
    assert_eq!(global_only["name"], "only_global");
    let global_shadowed = parsed(
        state_tools::agent_show(
            &controller,
            &json!({"name": "shared_global", "scope": "global"}),
            &ctx,
        )
        .unwrap(),
    );
    assert_eq!(global_shadowed["scope"], "global");
    assert_eq!(global_shadowed["system_prompt"], "prompt");
    let proj_shadowed = parsed(
        state_tools::agent_show(
            &controller,
            &json!({"name": "shared_global", "scope": "project"}),
            &ctx,
        )
        .unwrap(),
    );
    assert_eq!(proj_shadowed["scope"], "project");
    assert_eq!(proj_shadowed["system_prompt"], "project override");

    // 3. tool_catalog respects explicit allow-list entries for fallback tools.
    let allow = vec!["agent_edit".to_string(), "skill_create".to_string()];
    let catalog = parsed(state_tools::tool_catalog(&controller, &json!({}), &ctx, &allow).unwrap());
    let tools = catalog["tools"].as_array().unwrap();
    let vis = |name: &str| {
        tools.iter().find(|row| row["name"] == name).unwrap()["visible_to_current_agent"]
            .as_bool()
            .unwrap()
    };
    assert!(vis("agent_edit"), "explicitly allowed agent_edit hidden");
    assert!(
        vis("skill_create"),
        "explicitly allowed skill_create hidden"
    );
    assert!(!vis("agent_delete"), "disallowed agent_delete shown");

    // 4. card_transcript_read returns the sessions list.
    let card = controller
        .board
        .create_card(&project, "Transcript card", "Body", 2, &[])
        .unwrap();
    let session = controller
        .sessions
        .create("worker", &project, "Run")
        .unwrap();
    controller
        .sessions
        .link_card(&card.id, &session.id)
        .unwrap();
    controller
        .sessions
        .append(&session.id, "user", "hello")
        .unwrap();
    let transcript = parsed(
        state_tools::card_transcript_read(&controller, &json!({"card_id": card.id}), &ctx).unwrap(),
    );
    assert_eq!(transcript["sessions"], json!([session.id]));
    assert_eq!(transcript["session_count"], 1);

    // 5. providers_list includes the concurrency field (null when unset, 0 when paused, n when limited).
    controller
        .providers
        .upsert(&harness::provider_config::ProviderConfig {
            id: "prv-conc".into(),
            name: "Conc".into(),
            kind: ProviderKind::Local,
            model: "m1".into(),
            endpoint: None,
            auth: AuthSource::None,
            protocol: ProviderProtocol::OpenAI,
            models: vec!["m1".into()],
            model_source: None,
            context_windows: Default::default(),
            modalities: Default::default(),
            models_dev_provider: None,
            enabled: true,
            headers: Default::default(),
            request_timeout_secs: None,
            max_retries: None,
            retry_base_delay_ms: None,
            reasoning_effort: Default::default(),
            tls_skip_verify: false,
        })
        .unwrap();
    let get_conc = || {
        let listed = parsed(state_tools::providers_list(&json!({}), &ctx).unwrap());
        listed["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "prv-conc")
            .unwrap()["concurrency"]
            .clone()
    };
    assert_eq!(get_conc(), Value::Null);
    controller.gate.set_limit("prv-conc", Some(3)).unwrap();
    assert_eq!(get_conc(), json!(3));
    controller.gate.set_limit("prv-conc", Some(0)).unwrap();
    assert_eq!(get_conc(), json!(0));
    controller.gate.set_limit("prv-conc", None).unwrap();
    assert_eq!(get_conc(), Value::Null);
}

#[test]
fn memory_validates_salience_confidence_and_nonempty_old_text() {
    let (controller, project) = fixture("memory-validate");
    let ctx = context(&controller, &project, "orchestrator");
    let registry = harness::tools::ToolRegistry::builtins();
    let egress = harness::tools::ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    };

    for bad in [json!(-0.1), json!(1.5), json!("high")] {
        for key in ["salience", "confidence"] {
            let mut op = json!({"action": "add", "content": "fact"});
            op[key] = bad.clone();
            let err = registry
                .call(
                    "memory",
                    &json!({"target": "project", "operations": [op]}),
                    &ctx,
                    &egress,
                )
                .unwrap_err();
            assert!(
                matches!(err, harness::tools::ToolError::BadArguments(_)),
                "{key}={bad}: {err}"
            );
        }
    }
    // Empty old_text in patch and remove must be rejected as BadArguments.
    for op in [
        json!({"action": "patch", "old_text": "", "content": "updated"}),
        json!({"action": "remove", "old_text": ""}),
    ] {
        let err = registry
            .call(
                "memory",
                &json!({"target": "project", "operations": [op]}),
                &ctx,
                &egress,
            )
            .unwrap_err();
        assert!(
            matches!(err, harness::tools::ToolError::BadArguments(_)),
            "{op}: {err}"
        );
    }
    // Valid boundary values succeed.
    assert!(registry
        .call(
            "memory",
            &json!({
                "target": "project",
                "operations": [{"action": "add", "content": "edge fact", "salience": 0.0, "confidence": 1.0}]
            }),
            &ctx,
            &egress,
        )
        .is_ok());
}
