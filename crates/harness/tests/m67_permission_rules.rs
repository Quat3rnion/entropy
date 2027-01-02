use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::messaging::{Channel, Messaging};
use harness::plugin_api::PluginStore;
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, PermissionStore};
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use harness::workspace::Workspace;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

fn context(repo: &DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(Workspace::new(repo.root.clone())),
        card_id: "own-card".into(),
        owner: "alice".into(),
        services: ToolServices {
            project: Some("own-project".into()),
            ..Default::default()
        },
        board: None,
        journal: None,
    }
}

fn run(
    ctx: &ToolContext,
    options: RunOptions,
    calls: &[(&str, Value)],
) -> Result<Vec<String>, String> {
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(
                calls
                    .iter()
                    .enumerate()
                    .map(|(i, (name, arguments))| ToolCall {
                        id: i.to_string(),
                        name: name.to_string(),
                        arguments: arguments.clone(),
                    })
                    .collect(),
            ),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    loop_
        .run_with("test", ProjectPolicy::scripted(), ctx, options)
        .map(|steps| steps.into_iter().map(|s| s.result.output).collect())
        .map_err(|err| err.to_string())
}

#[test]
fn messaging_identity_and_channel_are_bound_to_the_caller() {
    let repo = DisposableRepo::new("m67-mail");
    let mut ctx = context(&repo);
    let mail = Arc::new(Messaging::open_in_memory().unwrap());
    ctx.services.messaging = Some(mail.clone());
    for (project, worker) in [
        ("own-project", "alice"),
        ("own-project", "bob"),
        ("other-project", "alice"),
        ("other-project", "carol"),
    ] {
        mail.worker(project, worker).unwrap();
    }
    let call = |args| run(&ctx, RunOptions::default(), &[("agent_message", args)]);
    for (project, worker) in [("own-project", "bob"), ("other-project", "alice")] {
        for tool in [
            json!({"tool":"unread", "limit":10}),
            json!({"tool":"ask", "recipient":"alice", "body":"not the caller"}),
        ] {
            assert!(call(json!({"project":project,"worker":worker,"tool":tool})).is_err());
        }
    }
    for tool in [
        json!({"tool":"join", "channel":{"feature":"other-card"}}),
        json!({"tool":"post", "channel":{"feature":"other-card"}, "body":"wrong card"}),
        json!({"tool":"ask", "recipient":"carol", "body":"wrong project"}),
    ] {
        assert!(call(json!({"tool":tool})).is_err());
    }
    let schema = harness::tools::schema("agent_message").unwrap();
    assert!(schema["input_schema"]["properties"]["worker"].is_null());
    call(json!({"tool":{"tool":"ask", "recipient":"bob", "body":"hello"}})).unwrap();
    let unread = mail
        .worker("own-project", "bob")
        .unwrap()
        .unread(10)
        .unwrap();
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0].message.sender, "alice");
    assert!(
        call(json!({"tool":{"tool":"process","id":unread[0].message.id,"delivery":"ack"}}))
            .is_err()
    );

    let own_channel = Channel::Feature(ctx.card_id.clone());
    mail.worker("own-project", "bob")
        .unwrap()
        .join(&own_channel)
        .unwrap();
    call(json!({"tool":{"tool":"join","channel":own_channel}})).unwrap();
    call(json!({"tool":{"tool":"post","channel":own_channel,"body":"card update"}})).unwrap();
    assert_eq!(
        mail.worker("own-project", "bob")
            .unwrap()
            .unread(10)
            .unwrap()
            .len(),
        2
    );
}

/// An impersonation attempt is an authorization refusal: it ends the run
/// with a denied message instead of returning the error to the model.
#[test]
fn impersonation_refusal_ends_the_run_with_a_denied_message() {
    let repo = DisposableRepo::new("m67-denied");
    let mut ctx = context(&repo);
    let mail = Arc::new(Messaging::open_in_memory().unwrap());
    ctx.services.messaging = Some(mail.clone());
    mail.worker("other-project", "carol").unwrap();
    let call = |args| run(&ctx, RunOptions::default(), &[("agent_message", args)]);
    // Setting the sender or project impersonates another identity.
    let err = call(json!({"project": "other-project", "worker": "bob",
        "tool": {"tool": "unread", "limit": 10}}))
    .unwrap_err();
    assert!(
        err.contains("denied:"),
        "expected a denied refusal, got: {err}"
    );
    // A recipient outside the caller's project is a scope refusal.
    let err = call(json!({"tool": {"tool": "ask", "recipient": "carol", "body": "wrong project"}}))
        .unwrap_err();
    assert!(
        err.contains("denied:"),
        "expected a denied refusal, got: {err}"
    );
}

fn set(store: &PermissionStore, policy: Value) {
    let policy: PermissionSet = serde_json::from_value(policy).unwrap();
    store.set("worker", &policy).unwrap();
}

fn gated<'a>(store: &'a PermissionStore, session: Option<&'a str>) -> RunOptions<'a> {
    RunOptions {
        permissions: Some(store),
        session_id: session,
        approval_wait: Some(Duration::ZERO),
        ..Default::default()
    }
}

#[test]
fn path_globs_match_normalized_paths_last_match_wins_and_batch_checks_resources() {
    use std::os::unix::fs::symlink;
    let repo = DisposableRepo::new("m67-path");
    let ctx = context(&repo);
    std::fs::create_dir_all(ctx.root.join("src/private")).unwrap();
    std::fs::write(ctx.root.join("src/a.rs"), "allowed file").unwrap();
    std::fs::write(ctx.root.join("src/private/b.rs"), "blocked file").unwrap();
    symlink("src/private", ctx.root.join("alias")).unwrap();
    let store = PermissionStore::open_in_memory().unwrap();
    set(
        &store,
        json!({"default":"deny","rules":[
            {"tool":"read", "path":"src/**", "permission":"ask"},
            {"tool":"read", "path":"src/?.rs", "permission":"allow"},
            {"tool":"read", "path":"src/private/*", "permission":"deny"}
        ]}),
    );
    let read = |path| ("read", json!({"path":path}));
    assert!(
        run(&ctx, gated(&store, None), &[read("src/a.rs")]).unwrap()[0].contains("allowed file")
    );
    for path in ["src/private/b.rs", "alias/b.rs", "src/../src/private/b.rs"] {
        assert!(run(&ctx, gated(&store, None), &[read("src/a.rs"), read(path)]).is_err());
        assert!(store.pending(None).unwrap().is_empty(), "{path}");
    }
    set(
        &store,
        json!({"default":"allow","rules":[
            {"tool":"read", "path":"src/private/*", "permission":"deny"}
        ]}),
    );
    let err = run(&ctx, gated(&store, None), &[read("alias/b.rs")]).unwrap_err();
    assert!(err.contains("denied"), "{err}");
    let err = run(
        &ctx,
        gated(&store, None),
        &[read("src/../src/private/b.rs")],
    )
    .unwrap_err();
    assert!(err.contains("permission resource"), "{err}");
}

#[test]
fn attributed_edit_respects_broad_allow_followed_by_narrow_deny() {
    let repo = DisposableRepo::new("m67-edit");
    let ctx = context(&repo);
    std::fs::create_dir_all(ctx.root.join("src/private")).unwrap();
    std::fs::write(ctx.root.join("src/a.rs"), "old").unwrap();
    std::fs::write(ctx.root.join("src/private/b.rs"), "old").unwrap();
    let store = PermissionStore::open_in_memory().unwrap();
    set(
        &store,
        json!({"default":"deny","order":"last_match","rules":[
            {"tool":"attributed_edit","path":"src/**","permission":"allow"},
            {"tool":"attributed_edit","path":"src/private/**","permission":"deny"}
        ]}),
    );
    let edit = |path| ("attributed_edit", json!({"path":path, "after":"new"}));
    let err = run(&ctx, gated(&store, None), &[edit("src/private/b.rs")]).unwrap_err();
    assert!(err.contains("denied"), "{err}");
    assert_eq!(
        std::fs::read_to_string(ctx.root.join("src/private/b.rs")).unwrap(),
        "old"
    );
    run(&ctx, gated(&store, None), &[edit("src/a.rs")]).unwrap();
    assert_eq!(
        std::fs::read_to_string(ctx.root.join("src/a.rs")).unwrap(),
        "new"
    );
}

#[test]
fn command_host_mcp_and_skill_rules_gate_the_actual_call() {
    let repo = DisposableRepo::new("m67-matchers");
    let ctx = context(&repo);
    let store = PermissionStore::open_in_memory().unwrap();
    set(
        &store,
        json!({"default":"ask","rules":[
            {"tool":"managed_shell","command":"git push*","permission":"deny"},
            {"tool":"managed_shell","command":"git status *","permission":"deny"},
            {"tool":"browser","host":"*.GitHub.com","permission":"deny"},
            {"tool":"mcp","server":"docs-?","name":"lookup*","permission":"deny"},
            {"tool":"skill_view","skill":"deploy-*","permission":"deny"}
        ]}),
    );
    for (tool, args) in [
        ("managed_shell", json!({"command":"git status"})),
        ("managed_shell", json!({"command":"printf ok && git push"})),
        ("managed_shell", json!({"command":"printf ok; git push"})),
        ("managed_shell", json!({"command":"printf ok | git push"})),
        (
            "managed_shell",
            json!({"command":"printf ok; 'git' \"push\""}),
        ),
        (
            "browser",
            json!({"action":"open","url":"https://API.GITHUB.COM:443/"}),
        ),
        (
            "mcp",
            json!({"action":"call","server":"docs-a","tool":"lookup_item"}),
        ),
        ("skill_view", json!({"name":"deploy-app"})),
    ] {
        let err = run(&ctx, gated(&store, None), &[(tool, args)]).unwrap_err();
        assert!(err.contains("denied"), "{err}");
    }
    for (tool, args) in [
        ("managed_shell", json!({"command":"printf 'x; git push'"})),
        (
            "browser",
            json!({"action":"open","url":"https://api.github.com.example/"}),
        ),
        (
            "mcp",
            json!({"action":"call","server":"docs-a","tool":"status"}),
        ),
    ] {
        assert!(run(&ctx, gated(&store, None), &[(tool, args)]).unwrap()[0]
            .contains("awaits operator approval"));
    }
    let err = run(
        &ctx,
        gated(&store, None),
        &[(
            "managed_shell",
            json!({"command":"if true; then printf local; fi"}),
        )],
    )
    .unwrap_err();
    assert!(err.contains("command syntax is not supported"), "{err}");
}

#[test]
fn web_search_matches_configured_provider_not_model_text() {
    let repo = DisposableRepo::new("m67-search");
    let mut ctx = context(&repo);
    let plugins = Arc::new(PluginStore::open_in_memory().unwrap());
    let id = harness::web_search::bundled::ID;
    harness::web_search::bundled::ensure_registered(&plugins).unwrap();
    plugins
        .set_config(
            id,
            &json!({"provider":"searxng","base_url":"https://search.example.test/"}),
        )
        .unwrap();
    ctx.services.plugins = Some(plugins);
    let store = PermissionStore::open_in_memory().unwrap();
    set(
        &store,
        json!({"default":"ask","rules":[
            {"tool":"web_search","host":"*.example.test","permission":"deny"}
        ]}),
    );
    let err = run(
        &ctx,
        gated(&store, None),
        &[(
            "web_search",
            json!({"query":"site:other.test docs", "url":"https://other.test"}),
        )],
    )
    .unwrap_err();
    assert!(err.contains("denied"), "{err}");
}

#[test]
fn old_policy_json_keeps_specificity_and_first_tie() {
    let policy: PermissionSet = serde_json::from_value(json!({"default":"deny","rules":[
        {"pattern":"read","permission":"allow"},
        {"pattern":"read","permission":"deny"},
        {"pattern":"r*","permission":"ask"},
        {"pattern":"*","permission":"deny"}
    ]}))
    .unwrap();
    use harness::tool_permissions::ToolPermission::*;
    assert_eq!(policy.evaluate("read"), Allow);
    assert_eq!(policy.evaluate("render"), Ask);
    assert_eq!(policy.evaluate("other"), Deny);
}

#[test]
fn mixed_set_uses_last_match_for_all_rules_not_just_matching_resources() {
    let policy = |rules| -> PermissionSet {
        serde_json::from_value(json!({"default":"deny","order":"last_match","rules":rules}))
            .unwrap()
    };
    use harness::tool_permissions::ToolPermission::*;
    assert_eq!(
        policy(json!([
            {"pattern":"*", "permission":"allow"},
            {"pattern":"read", "permission":"deny"},
            {"tool":"read", "path":"src/**", "permission":"allow"}
        ]))
        .evaluate("read"),
        Deny,
    );
    assert_eq!(
        policy(json!([
            {"pattern":"read", "permission":"deny"},
            {"pattern":"*", "permission":"allow"},
            {"tool":"read", "path":"src/**", "permission":"allow"}
        ]))
        .evaluate("read"),
        Allow,
    );
}

#[test]
fn approval_api_remembers_only_the_requested_resource_and_scope() {
    let repo = DisposableRepo::new("m67-approval");
    let ctx = context(&repo);
    let state = repo.root.join("state");
    let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    let api = Api::new(controller.clone());
    let store = &controller.permissions;
    set(
        store,
        json!({"default":"deny","rules":[{"pattern":"read","permission":"ask"}]}),
    );
    std::fs::write(repo.root.join("other.rs"), "other").unwrap();
    let read = |session, path, offset| {
        run(
            &ctx,
            gated(store, session),
            &[("read", json!({"path":path, "offset":offset}))],
        )
        .unwrap()
        .remove(0)
    };
    let approve = |request: &str, remember| {
        api.handle(
            "POST",
            &format!("/api/permissions/approvals/{request}/approve"),
            &json!({"remember":remember}).to_string(),
        )
    };
    assert!(read(Some("one"), "app.rs", 0).contains("awaits"));
    let pending = store.pending(None).unwrap();
    let event = serde_json::to_value(&pending[0]).unwrap();
    assert_eq!(event["resources"][0]["path"], "app.rs");
    assert_eq!(approve(&pending[0].id, "session").0, 200);
    assert!(!read(Some("one"), "app.rs", 1).contains("awaits"));
    assert!(read(Some("two"), "app.rs", 0).contains("awaits"));
    assert!(read(Some("one"), "other.rs", 0).contains("awaits"));

    let pending = store.pending(None).unwrap();
    let other = pending
        .iter()
        .find(|r| serde_json::to_value(r).unwrap()["resources"][0]["path"] == "other.rs")
        .unwrap();
    assert_eq!(approve(&other.id, "project").0, 200);
    assert!(!read(Some("two"), "other.rs", 1).contains("awaits"));
    let mut foreign = context(&repo);
    foreign.services.project = Some("foreign".into());
    assert!(run(
        &foreign,
        gated(store, Some("one")),
        &[("read", json!({"path":"other.rs"}))]
    )
    .unwrap()[0]
        .contains("awaits"));
    let policy = serde_json::to_value(
        PermissionStore::open(&state.join("permissions.db"))
            .unwrap()
            .get("worker")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        policy["rules"][1],
        json!({"tool":"read","path":"other.rs","permission":"allow","literal":true,"project":"own-project"})
    );
    set(
        store,
        json!({"default":"deny","rules":[{"pattern":"read","permission":"ask"}]}),
    );
    assert!(read(Some("two"), "other.rs", 1).contains("awaits"));
}

#[test]
fn once_is_consumed_after_one_matching_call() {
    let repo = DisposableRepo::new("m67-once");
    let ctx = context(&repo);
    let store = PermissionStore::open_in_memory().unwrap();
    set(
        &store,
        json!({"default":"ask","order":"last_match","rules":[]}),
    );
    let call = |session| {
        run(
            &ctx,
            gated(&store, Some(session)),
            &[("read", json!({"path":"app.rs"}))],
        )
        .unwrap()
        .remove(0)
    };
    assert!(call("one").contains("awaits"));
    let first_id = store.pending(None).unwrap()[0].id.clone();
    store.approve(&first_id).unwrap();
    assert!(call("two").contains("awaits"));
    assert!(!call("one").contains("awaits"));
    assert!(call("one").contains("awaits"));
    assert_eq!(store.pending(None).unwrap().len(), 2);
}

/// Acking the caller's own mail out of order is an ordering mistake, not a
/// scope refusal: the error goes back to the model and the run continues.
/// Acking mail that was never delivered to the caller ends the run.
#[test]
fn an_out_of_order_ack_of_own_mail_is_recoverable_but_foreign_mail_is_denied() {
    let repo = DisposableRepo::new("m67-ack-order");
    let mut ctx = context(&repo);
    let mail = Arc::new(Messaging::open_in_memory().unwrap());
    ctx.services.messaging = Some(mail.clone());
    for worker in ["alice", "bob", "carol"] {
        mail.worker("own-project", worker).unwrap();
    }
    let bob = mail.worker("own-project", "bob").unwrap();
    bob.ask("alice", "first").unwrap();
    let second = bob.ask("alice", "second").unwrap();
    let for_carol = bob.ask("carol", "not for alice").unwrap();
    let call = |args| run(&ctx, RunOptions::default(), &[("agent_message", args)]);
    let outputs = call(json!({"tool":{"tool":"process","id":second,"delivery":"ack"}}))
        .expect("an out-of-order ack of own mail must not end the run");
    assert!(
        outputs
            .iter()
            .any(|output| output.contains("not the next unread delivery")),
        "{outputs:?}"
    );
    let ended = call(json!({"tool":{"tool":"process","id":for_carol,"delivery":"ack"}}))
        .expect_err("acking another worker's mail must end the run");
    assert!(ended.contains("denied"), "{ended}");
}

#[test]
fn saving_one_project_shell_grant_does_not_hard_deny_complex_syntax() {
    let repo = DisposableRepo::new("m67-shell-fallback");
    let ctx = context(&repo);
    let store = PermissionStore::open_in_memory().unwrap();
    set(
        &store,
        json!({"default":"ask","rules":[
            {"tool":"managed_shell","command":"git status","permission":"allow","literal":true,"project":"own-project"}
        ]}),
    );
    let output = run(
        &ctx,
        gated(&store, Some("s")),
        &[(
            "managed_shell",
            json!({"command":"cargo test 2>&1 | tail -20"}),
        )],
    )
    .unwrap();
    assert!(output[0].contains("awaits operator approval"), "{output:?}");
    let pending = store.pending(None).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].remember_options,
        vec![harness::tool_permissions::Remember::Once]
    );

    set(
        &store,
        json!({"default":"ask","rules":[
            {"tool":"managed_shell","command":"git push","permission":"deny","literal":true,"project":"own-project"}
        ]}),
    );
    let err = run(
        &ctx,
        gated(&store, Some("s")),
        &[(
            "managed_shell",
            json!({"command":"cargo test 2>&1 | tail -20"}),
        )],
    )
    .unwrap_err();
    assert!(err.contains("command syntax is not supported"), "{err}");

    let ask_store = PermissionStore::open_in_memory().unwrap();
    set(
        &ask_store,
        json!({"default":"allow","rules":[
            {"tool":"managed_shell","command":"git push","permission":"ask","literal":true,"project":"own-project"}
        ]}),
    );
    let output = run(
        &ctx,
        gated(&ask_store, Some("s")),
        &[("managed_shell", json!({"command":"git push 2>&1"}))],
    )
    .unwrap();
    assert!(output[0].contains("awaits operator approval"), "{output:?}");
    let pending = ask_store.pending(None).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].remember_options,
        vec![harness::tool_permissions::Remember::Once]
    );
}
