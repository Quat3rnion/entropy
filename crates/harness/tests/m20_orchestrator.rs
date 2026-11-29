use harness::orchestrator::{prepare, ChatResponse, OrchestratorAction};
use serde_json::json;

#[test]
fn prepares_slash_actions_without_claiming_execution() {
    use OrchestratorAction::*;

    let cases = [
        (
            " \t/goal verify the build",
            "/goal",
            SetGoal("verify the build".into()),
            "requested",
        ),
        ("/stop", "/stop", Cancel, "requested"),
        (
            "/compact",
            "/compact",
            RunTool {
                name: "compact".into(),
                arguments: json!({"method": "soft", "focus": null}),
            },
            "requested",
        ),
        (
            "/compact keep decisions",
            "/compact",
            RunTool {
                name: "compact".into(),
                arguments: json!({"method": "soft", "focus": "keep decisions"}),
            },
            "requested",
        ),
        (
            "/shake",
            "/shake",
            RunTool {
                name: "shake".into(),
                arguments: json!({"target": "elide"}),
            },
            "requested",
        ),
        (
            "/shake images",
            "/shake",
            RunTool {
                name: "shake".into(),
                arguments: json!({"target": "images"}),
            },
            "requested",
        ),
    ];

    for (input, command, action, text) in cases {
        let response = prepare(input, &[], &[]);
        assert_eq!(response.commands, [command], "{input}");
        assert_eq!(response.actions, [action], "{input}");
        assert!(response.text.contains(text), "{input}: {response:?}");
    }
}

#[test]
fn informational_commands_defer_to_the_controller_or_show_local_help() {
    let cases = [
        ("/plan verify the build", "generate a plan"),
        ("/clear", "reset the session context"),
        ("/status", "session status"),
        ("/usage", "usage data"),
        ("/skills", "available skills"),
        ("/mcp", "MCP server details"),
        ("/tools", "available tools"),
        ("/diff", "the current diff"),
        ("/review", "review results"),
        ("/doctor", "diagnostics"),
    ];
    for (input, detail) in cases {
        let response = prepare(input, &[], &[]);
        assert_eq!(response.actions, [OrchestratorAction::None], "{input}");
        assert!(response.text.contains("controller"), "{response:?}");
        assert!(response.text.contains(detail), "{response:?}");
    }
    let help = prepare("/help", &[], &[]);
    assert_eq!(help.actions, [OrchestratorAction::None]);
    assert!(help.text.contains("/goal <text>"));
}

#[test]
fn slash_errors_never_prepare_tool_calls() {
    let tools = ["read".into()];
    let unknown = prepare("/missing @read", &[], &tools);
    assert_eq!(
        unknown.actions,
        [OrchestratorAction::UnknownCommand("/missing".into())]
    );
    assert!(unknown.text.contains("Unknown slash command"));
    assert!(unknown.commands.is_empty());
    assert!(unknown.tool_calls.is_empty());

    for (input, error) in [
        ("/goal", "Usage: /goal <text>"),
        ("/plan", "Usage: /plan <text>"),
        ("/shake files", "Usage: /shake [elide|images|thinking]"),
        ("/stop @read", "/stop does not take arguments."),
    ] {
        let response = prepare(input, &[], &tools);
        assert_eq!(response.text, error);
        assert!(response.commands.is_empty());
        assert!(response.actions.is_empty());
        assert!(response.tool_calls.is_empty());
    }
}

#[test]
fn plain_text_is_echoed_without_actions() {
    for input in [
        "",
        " \t",
        "  Please review /goal in the manual.\n",
        "Email ops@read.",
    ] {
        let response = prepare(input, &[], &["read".into()]);
        assert_eq!(response.text, input);
        assert!(response.commands.is_empty());
        assert!(response.skills.is_empty());
        assert!(response.tool_calls.is_empty());
        assert!(response.actions.is_empty());
    }
}

#[test]
fn filters_multiple_skill_and_tool_references() {
    let response = prepare(
        "Use $code-review, ($tdd), $missing, then @read and @offline.",
        &["code-review".into(), "tdd".into()],
        &["read".into()],
    );
    assert_eq!(response.skills, ["code-review", "tdd"]);
    assert_eq!(response.tool_calls, ["read"]);
    assert_eq!(
        response.actions,
        [OrchestratorAction::RunTool {
            name: "read".into(),
            arguments: json!({}),
        }]
    );
    assert!(response.text.contains("Skill $missing is unavailable."));
    assert!(response.text.contains("Tool @offline is unavailable."));
}

#[test]
fn parses_each_tool_object_and_keeps_references_in_values_inert() {
    let response = prepare(
        r#"@read {"path":"a } @status $tdd","options":{"limit":2}} @unknown {"note":"@status"} @status{"full":true} @read"#,
        &["tdd".into()],
        &["read".into(), "status".into()],
    );
    assert!(response.skills.is_empty());
    assert_eq!(response.tool_calls, ["read", "status", "read"]);
    assert_eq!(
        response.actions,
        [
            OrchestratorAction::RunTool {
                name: "read".into(),
                arguments: json!({"path":"a } @status $tdd", "options":{"limit":2}}),
            },
            OrchestratorAction::RunTool {
                name: "status".into(),
                arguments: json!({"full": true}),
            },
            OrchestratorAction::RunTool {
                name: "read".into(),
                arguments: json!({}),
            },
        ]
    );
    assert!(response.text.contains("Tool @unknown is unavailable."));
}

#[test]
fn does_not_replace_a_malformed_tool_object_with_defaults() {
    let response = prepare(
        r#"@read {"path": "@status""#,
        &[],
        &["read".into(), "status".into()],
    );
    assert!(response.text.contains("Invalid JSON arguments for @read."));
    assert!(response.tool_calls.is_empty());
    assert!(response.actions.is_empty());
}

#[test]
fn prepares_references_in_valid_slash_inputs() {
    let response = prepare(
        "/goal check logs with $tdd and @read",
        &["tdd".into()],
        &["read".into()],
    );
    assert_eq!(response.commands, ["/goal"]);
    assert_eq!(response.skills, ["tdd"]);
    assert_eq!(response.tool_calls, ["read"]);
    assert_eq!(
        response.actions,
        [
            OrchestratorAction::SetGoal("check logs with $tdd and @read".into()),
            OrchestratorAction::RunTool {
                name: "read".into(),
                arguments: json!({}),
            },
        ]
    );
}

#[test]
fn serializes_actions_with_lowercase_tags() {
    let response = prepare("/goal verify with @read", &[], &["read".into()]);
    let value = serde_json::to_value(&response).unwrap();
    assert_eq!(value["actions"][0]["type"], "set_goal");
    assert_eq!(value["actions"][1]["type"], "run_tool");
    assert_eq!(
        serde_json::from_value::<ChatResponse>(value).unwrap(),
        response
    );
}
