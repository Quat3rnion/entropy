#![cfg(target_os = "linux")]

#[path = "support/workstation.rs"]
mod fixture;
use serde_json::json;

#[test]
fn terminal_remembers_cwd_exports_functions_and_aliases() {
    let f = fixture::TerminalFixture::new();
    f.repo.write("subdir/file", "terminal fixture");
    f.shell(
        "cd subdir; export PHASE=one; say_phase() { echo \"$PHASE\"; }; alias location='pwd -P'",
    );
    let next = f.shell("say_phase; location");
    assert!(next.starts_with("exit 0 "), "{next}");
    assert!(next.lines().any(|line| line == "one"), "{next}");
    assert!(
        next.contains("[terminal default · cwd subdir · env +1"),
        "{next}"
    );
}

#[test]
fn profile_runs_once_and_reload_starts_clean_on_failure() {
    let f = fixture::TerminalFixture::new();
    f.repo.write("subdir/file", "fixture");
    f.repo.write(
        ".entropy/terminal.sh",
        "cd subdir; export FROM_PROFILE=yes\n",
    );
    let first = f.shell("printf '%s\\n' \"$FROM_PROFILE\"");
    assert!(first.contains("\nyes\n"), "{first}");
    f.shell("export FROM_PROFILE=overridden");
    assert!(f.shell("echo \"$FROM_PROFILE\"").contains("\noverridden\n"));
    f.call("terminal", json!({"action":"reset"})).unwrap();
    f.repo.write(
        ".entropy/terminal.sh",
        "cd subdir; export FROM_PROFILE=leaked; false\n",
    );
    let clean =
        f.shell("test -z \"${FROM_PROFILE+x}\" && test \"$PWD\" != \"${PWD%/subdir}\"/subdir");
    assert!(clean.starts_with("exit 0 "), "{clean}");
    assert!(
        clean.contains("[terminal profile failed; started clean]"),
        "{clean}"
    );
}

#[test]
fn named_terminals_are_isolated_and_max_four_including_default() {
    let f = fixture::TerminalFixture::new();
    for name in ["build", "web", "test"] {
        f.call(
            "managed_shell",
            json!({"terminal":name, "command":"export NAMED=yes"}),
        )
        .unwrap();
    }
    assert!(f.shell("test -z \"${NAMED+x}\"").starts_with("exit 0 "));
    let extra = f
        .call("managed_shell", json!({"terminal":"extra", "command":":"}))
        .unwrap_err();
    assert!(extra.contains("at most 4"), "{extra}");
    f.call("terminal", json!({"terminal":"build", "action":"close"}))
        .unwrap();
    assert!(f
        .call("managed_shell", json!({"terminal":"extra", "command":":"}))
        .is_ok());
    assert!(f.call("terminal", json!({"action":"close"})).is_err());
}

#[test]
fn secrets_are_masked_and_non_toolchain_path_is_refused() {
    let f = fixture::TerminalFixture::new();
    let invalid = f.shell("export PATH=/dev/invalid:\"$PATH\"; export SAMPLE_SECRET='synthetic-opaque-value'; export OTHER=\"$SAMPLE_SECRET\"; printf '%s\\n' \"$SAMPLE_SECRET\"");
    assert!(invalid.contains("[PATH change refused"), "{invalid}");
    assert!(
        invalid.contains("[REDACTED]") && !invalid.contains("synthetic-opaque-value"),
        "{invalid}"
    );
    let next = f.shell("test -z \"${SAMPLE_SECRET+x}${OTHER+x}\" && [[ $PATH != /dev/invalid:* ]]");
    assert!(next.starts_with("exit 0 "), "{next}");
    let valid = f.shell("export PATH=\"$HOME/bin:$PATH\"; shopt -s nullglob");
    assert!(!valid.contains("PATH change refused"), "{valid}");
    let next = f.shell("[[ $PATH == \"$HOME/bin:\"* ]] && shopt -q nullglob");
    assert!(next.starts_with("exit 0 "), "{next}");
    let link = f
        .shell("ln -s /dev \"$HOME/not-a-toolchain\"; export PATH=\"$HOME/not-a-toolchain:$PATH\"");
    assert!(link.contains("PATH change refused"), "{link}");
}

#[test]
fn stored_secret_env_does_not_persist_inside_terminal_state_or_transcript() {
    use harness::agent::{
        AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel,
        ToolCall,
    };
    use harness::tools::{InteractionContext, ToolRegistry};
    let f = fixture::TerminalFixture::new();
    let project = f.ctx.services.project.as_deref().unwrap();
    let session = f
        .controller
        .sessions
        .create("worker", project, "secret fixture")
        .unwrap();
    let call = |name: &str, arguments| {
        ModelResponse::ToolCalls(vec![ToolCall {
            id: name.into(),
            name: name.into(),
            arguments,
        }])
    };
    let run = |calls: Vec<ModelResponse>, wait| {
        AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(calls))]),
            ToolRegistry::builtins(),
        )
        .run_with(
            "terminal secret fixture",
            ProjectPolicy::scripted(),
            &f.ctx,
            RunOptions {
                sessions: Some(&f.controller.sessions),
                session_id: Some(&session.id),
                interactions: Some(InteractionContext {
                    controller: &f.controller,
                    card_id: None,
                    session_id: Some(&session.id),
                }),
                interaction_wait: Some(wait),
                ..RunOptions::default()
            },
        )
    };
    let _ = run(
        vec![call(
            "secret_request",
            json!({"label":"fixture","reason":"verify secret scope","env":"INPUT","save_as":"ephemeral"}),
        )],
        std::time::Duration::ZERO,
    );
    let rows = f
        .controller
        .interactions
        .list(harness::interactions::Filter {
            project: Some(project),
            ..Default::default()
        })
        .unwrap();
    let api = harness::server::Api::new(f.controller.clone());
    let value = "fixture-opaque-m71";
    let result = api.handle(
        "POST",
        &format!("/api/interactions/{}/secret", rows[0].id),
        &json!({"value":value}).to_string(),
    );
    assert_eq!(result.0, 200, "{result:?}");
    let steps = run(vec![
        call("managed_shell", json!({"command":"export COPY=\"$INPUT\"; echo \"$INPUT\"; see() { :; }","secret_env":{"INPUT":"ephemeral"}})),
        call("managed_shell", json!({"command":"test -z \"${COPY+x}${INPUT+x}\" && see"})),
        ModelResponse::Text("Done.".into()),
    ], std::time::Duration::ZERO).unwrap();
    assert!(steps[0].result.output.contains("[REDACTED]"), "{steps:?}");
    assert!(steps[1].result.output.starts_with("exit 0 "), "{steps:?}");
    let transcript = f.controller.sessions.transcript(&session.id).unwrap();
    let data = serde_json::to_string(&transcript).unwrap();
    assert!(!data.contains(value), "{data}");
    assert!(!data.contains("export COPY"), "{data}");
}

#[test]
fn checkpoint_restore_replays_cwd_and_chat_request_has_brief() {
    let f = fixture::TerminalFixture::new();
    f.repo.write("subdir/file", "fixture");
    let project = f.ctx.services.project.as_deref().unwrap();
    harness::git_projects::locate(&f.controller.board, project, f.repo.root.to_str().unwrap())
        .unwrap();
    let session = f
        .controller
        .sessions
        .create("orchestrator", project, "check terminal state")
        .unwrap();
    let seen = fixture::provider(
        &f,
        vec![
            fixture::shell_reply("cd subdir"),
            fixture::answer(),
            fixture::shell_reply("cd .."),
            fixture::answer(),
            fixture::shell_reply("test \"${PWD##*/}\" = subdir"),
            fixture::answer(),
        ],
    );
    let chat = |message| {
        let result = f
            .controller
            .chat(project, Some(&session.id), message, None, None)
            .unwrap();
        assert!(result.error.is_none(), "{result:?}");
    };
    chat("Enter subdir.");
    chat("Leave subdir.");
    let api = harness::server::Api::new(f.controller.clone());
    let (status, body) = api.handle(
        "GET",
        &format!("/api/checkpoints?session={}", session.id),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let list: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(list[0]["terminal_state_id"].is_string(), "{list}");
    let checkpoint = list[0]["id"].as_str().unwrap();
    let (status, body) = api.handle(
        "POST",
        &format!("/api/checkpoints/{checkpoint}/restore"),
        "{}",
    );
    assert_eq!(status, 200, "{body}");
    chat("Report the working directory.");
    let requests = seen.lock().unwrap();
    let system = requests[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "system")
        .unwrap();
    assert!(!system["content"]
        .as_str()
        .unwrap()
        .contains("Terminal brief"));
    assert!(requests[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| message["role"] == "user"
            && message["content"].as_str().is_some_and(|text| {
                text.starts_with("[terminal brief]\n")
                    && text.contains("Terminal brief")
                    && text.ends_with("\n[/terminal brief]")
            })));
    let rows = f.controller.sessions.transcript(&session.id).unwrap();
    assert!(
        rows.iter().any(|row| !row.reverted
            && row.role == "tool"
            && row.text.contains("cwd subdir")
            && row.text.contains("exit 0")),
        "{rows:?}"
    );
    let last_tool = rows.iter().rev().find(|row| row.role == "tool").unwrap();
    assert!(
        last_tool.text.contains("cwd subdir") && last_tool.text.contains("exit 0"),
        "{last_tool:?}"
    );
}

#[test]
fn terminal_persists_state_when_command_sets_exit_trap() {
    let f = fixture::TerminalFixture::new();
    f.repo.write("subdir/file", "terminal trap fixture");
    let first = f.shell("trap 'true' EXIT; cd subdir; export TRAP_OK=yes");
    assert!(first.starts_with("exit 0 "), "{first}");
    assert!(
        first.contains("[terminal default · cwd subdir · env +1"),
        "{first}"
    );
    let next = f.shell("test \"${PWD##*/}\" = subdir && test \"$TRAP_OK\" = yes");
    assert!(next.starts_with("exit 0 "), "{next}");

    let status = f.shell("trap 'echo user-exit-ran' EXIT; cd ..; (exit 7)");
    assert!(status.starts_with("exit 7 "), "{status}");
    assert!(status.contains("user-exit-ran"), "{status}");
    let back = f.shell("test \"${PWD##*/}\" != subdir");
    assert!(back.starts_with("exit 0 "), "{back}");
}
