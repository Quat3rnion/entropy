use super::*;

#[test]
fn render_html_refuses_a_meta_refresh() {
    for html in [
        r#"<meta http-equiv="refresh" content="0;url=x">"#,
        r#"<META HTTP-EQUIV='Refresh' CONTENT=0>"#,
        "<meta content=0 http-equiv\n=\n refresh>",
        r#"<meta/http-equiv="&#114;efresh" content=0>"#,
        r#"<meta a=< http-equiv=refresh content=0>"#,
    ] {
        assert!(validate_render_html(html).is_err(), "{html}");
    }
    assert!(validate_render_html(r#"<meta http-equiv="content-type" content="a">"#).is_ok());
    assert!(validate_render_html("<meta charset=\"utf-8\"><p>refresh</p>").is_ok());
}

#[test]
fn resource_hold_guidance_reports_the_guard_stop_and_recovery_not_a_blind_retry() {
    let guidance = resource_hold_guidance(42);
    // The authoritative reason, never the generic nudge that invites a
    // blind retry of the very command that just exhausted its hold.
    assert!(guidance.contains(crate::resource_guard::HOLD_TIMEOUT));
    assert!(!guidance.contains("fix before retrying"));
    // The actual hold is reported, not a bare exit code.
    assert!(guidance.contains("about 42s"));
    // Recovery: isolate the hanging work, inspect lock lifetime, avoid retry.
    assert!(guidance.contains("do not retry"));
    assert!(guidance.contains("lock lifetime"));
    assert!(guidance.contains("Isolate"));
}

#[test]
fn missing_read_does_not_make_other_io_errors_recoverable() {
    let repo = crate::fixture::DisposableRepo::new("read-miss");
    let missing = repo.root.join("missing");
    assert!(workspace_path(&repo.root, "missing", None, false)
        .unwrap_err()
        .recoverable());
    assert!(!workspace_path(&repo.root, "missing", None, true)
        .unwrap_err()
        .recoverable());
    assert!(!workspace_path(&missing, "app.rs", None, false)
        .unwrap_err()
        .recoverable());
    assert!(!read_error("app.rs", std::io::ErrorKind::PermissionDenied.into()).recoverable());
}

#[test]
fn manual_schedule_run_dispatches_through_the_controller_path() {
    let controller = crate::controller::Controller::open_fixture(
        &crate::controller::Controller::scratch("tools-schedule-run"),
        1,
    )
    .unwrap();
    let project = controller.board.create_project("demo").unwrap();
    let schedule = controller
        .schedules
        .create_for_profile(
            &crate::scheduler::ScheduleTarget::Prompt {
                text: "manual probe".into(),
            },
            &project.id,
            crate::scheduler::ScheduleKind::Interval { seconds: 3600 },
            Utc::now(),
            crate::profiles::GENERAL,
        )
        .unwrap();
    let root = PathBuf::from("/arboretum/entropy-tools-schedule-run");
    let ctx = ToolContext {
        root: root.clone(),
        workspace: Arc::new(crate::workspace::Workspace::new(root)),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            schedules: Some(controller.schedules.clone()),
            project: Some(project.id.clone()),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    let result = call_schedule(
        &json!({"action": "run", "id": schedule.id}),
        &ctx,
        Some(&controller),
    )
    .expect("a manual run must go through the controller firing path");
    let outcome: Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(outcome["schedule_id"], schedule.id);
    assert!(
        outcome["ok"].is_boolean() && outcome["detail"].is_string(),
        "the tool must return the actual run outcome: {outcome}"
    );
    let after = controller.schedules.get(&schedule.id).unwrap().unwrap();
    assert!(after.last_at.is_some(), "the firing path records the run");
}

fn scratch_context(repo: &crate::fixture::DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(crate::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices::default(),
        board: None,
        journal: Some(Arc::new(crate::journal::Journal::open_in_memory().unwrap())),
    }
}

#[test]
fn a_missed_non_ascii_edit_is_an_error_with_a_hint() {
    let repo = crate::fixture::DisposableRepo::new("edit-hint");
    std::fs::write(repo.root.join("a.txt"), "// the caf\u{e9} opens\n").unwrap();
    for old in [
        "// caf\u{e9} \u{2192} done",
        "\u{2014}",
        "\u{6f22}\u{5b57}",
        "\u{d6}",
    ] {
        let error = ToolRegistry::builtins()
            .call(
                "attributed_edit",
                &json!({"path": "a.txt", "old_string": old, "new_string": "x"}),
                &scratch_context(&repo),
                &ToolEgress {
                    policy: NetworkPolicy::Offline,
                },
            )
            .unwrap_err();
        assert!(error.to_string().contains("was not found"), "{error}");
    }
}

#[test]
fn a_panic_in_one_tool_call_is_a_tool_error_and_stays_unrecorded() {
    use crate::agent::{
        AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel,
        ToolCall,
    };
    let repo = crate::fixture::DisposableRepo::new("tool-panic");
    std::fs::write(repo.root.join("a.txt"), "one\n").unwrap();
    let ledger_path = repo.root.join("effects.db");
    let ledger = crate::effect::EffectLedger::open(&ledger_path).unwrap();
    let call = |id: &str| {
        ModelResponse::ToolCalls(vec![ToolCall {
            id: id.to_string(),
            name: "read".to_string(),
            arguments: json!({"path": "a.txt"}),
        }])
    };
    let mut registry = ToolRegistry::builtins();
    registry.panic_on = Some("read");
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            call("c1"),
            call("c2"),
            ModelResponse::Text("done".into()),
        ]))]),
        registry,
    );
    let steps = loop_
        .run_with(
            "read a file",
            ProjectPolicy::scripted(),
            &scratch_context(&repo),
            RunOptions {
                effects: Some(&ledger),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert!(steps[0].result.output.starts_with("error:"), "{steps:?}");
    // The second identical call meets the unresolved record.
    assert!(steps[1].result.output.contains("not replayed"), "{steps:?}");
    let conn = rusqlite::Connection::open(&ledger_path).unwrap();
    let statuses: Vec<String> = conn
        .prepare("SELECT status FROM effect_records")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(statuses, ["pending"]);
}

#[test]
fn provider_image_tools_report_may_write_workspace() {
    let registry = ToolRegistry::builtins();
    assert!(registry.may_write_workspace("provider_image_generate", &json!({})));
    assert!(registry.may_write_workspace("provider_image_edit", &json!({})));
}

#[test]
fn store_image_and_render_enforces_plan_read_only_write_access_and_symlinks() {
    use base64::Engine;
    let repo = crate::fixture::DisposableRepo::new("image-write-guard");
    let ctx = scratch_context(&repo);
    let payload = json!({
        "mime": "image/png",
        "data_base64": base64::engine::general_purpose::STANDARD.encode([0x89u8, b'P', b'N', b'G']),
    });

    let err = web::store_image_and_render(&payload, &ctx, "test", None, true).unwrap_err();
    assert!(matches!(err, ToolError::EgressDenied(_)), "{err:?}");

    let mut deny_settings = crate::sandbox::ProjectSettings::default();
    deny_settings.sandbox.workspace = crate::sandbox::WorkspaceMode::Managed;
    deny_settings.sandbox.workspace_rules.write = vec!["src/**".into()];
    let deny_access = crate::sandbox::workspace_access(&deny_settings, None)
        .unwrap()
        .unwrap();
    let err =
        web::store_image_and_render(&payload, &ctx, "test", Some(&deny_access), false).unwrap_err();
    assert!(matches!(err, ToolError::Workspace(_)), "{err:?}");
    assert!(!repo.root.join(".entropy-images").exists());

    let outside = crate::fixture::DisposableRepo::new("image-write-outside");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside.root, repo.root.join(".entropy-images")).unwrap();
        let err = web::store_image_and_render(&payload, &ctx, "test", None, false).unwrap_err();
        assert!(matches!(err, ToolError::BadArguments(_)), "{err:?}");
        std::fs::remove_file(repo.root.join(".entropy-images")).unwrap();
    }

    let mut allow_settings = crate::sandbox::ProjectSettings::default();
    allow_settings.sandbox.workspace = crate::sandbox::WorkspaceMode::Managed;
    allow_settings.sandbox.workspace_rules.write = vec![".entropy-images/**".into()];
    let allow_access = crate::sandbox::workspace_access(&allow_settings, None)
        .unwrap()
        .unwrap();
    let out =
        web::store_image_and_render(&payload, &ctx, "test", Some(&allow_access), false).unwrap();
    assert!(out.contains(".entropy-images/gen-"), "{out}");
}

#[test]
fn read_line_mode_preserves_revision_and_model_preview() {
    let repo = crate::fixture::DisposableRepo::new("read-stream-preview");
    let content = format!(
        "alpha line\r\nbeta {}\ngamma line without trailing newline",
        "x".repeat(200)
    );
    std::fs::write(repo.root.join("doc.txt"), &content).unwrap();
    let ctx = scratch_context(&repo);
    let registry = ToolRegistry::builtins();
    registry.set_preview_limit(180);
    let mut preview = None;
    let result = registry
        .call_in_run(
            "read",
            &json!({"path": "doc.txt", "offset": 1, "limit": 2}),
            &ctx,
            &ToolEgress {
                policy: NetworkPolicy::Offline,
            },
            None,
            None,
            None,
            None,
            "",
            Some(&mut preview),
        )
        .unwrap();
    assert_eq!(
        result.revision,
        Some(crate::types::revision_of(content.as_bytes()))
    );
    assert!(result
        .output
        .contains(&format!("     2\tbeta {}\n", "x".repeat(200))));
    assert!(result
        .output
        .contains("     3\tgamma line without trailing newline\n"));
    assert!(result.output.contains("[1-3 of 3 lines] (end of file)"));
    assert!(
        preview.as_deref().is_some_and(
            |p| p.contains("bytes 12-") && p.contains(&format!(" of {}]", content.len()))
        ),
        "unexpected preview: {preview:?}"
    );
}

#[test]
fn append_preview_line_does_not_splice_across_multibyte_cap_boundary() {
    let mut page_buf = String::new();
    let mut page_full = false;
    append_preview_line(&mut page_buf, &mut page_full, "abcdé\n", 5);
    assert_eq!(page_buf, "abcd");
    assert!(page_full);
    append_preview_line(&mut page_buf, &mut page_full, "z\n", 5);
    assert_eq!(page_buf, "abcd");

    let mut tiny_buf = String::new();
    let mut tiny_full = false;
    append_preview_line(&mut tiny_buf, &mut tiny_full, "é\n", 1);
    assert_eq!(tiny_buf, "");
    assert!(tiny_full);
    append_preview_line(&mut tiny_buf, &mut tiny_full, "z\n", 1);
    assert_eq!(tiny_buf, "");

    let mut multi_buf = String::new();
    let mut multi_full = false;
    append_preview_line(&mut multi_buf, &mut multi_full, "ab\n", 10);
    append_preview_line(&mut multi_buf, &mut multi_full, "cd\n", 10);
    assert_eq!(multi_buf, "ab\ncd\n");
    assert!(!multi_full);
}
