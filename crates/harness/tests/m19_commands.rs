use harness::slash_commands::{catalog, evaluate, parse, CommandAction, SlashCommand};

#[test]
fn all_catalog_commands_parse() {
    let examples = [
        (
            "/goal test the build",
            SlashCommand::Goal("test the build".into()),
        ),
        (
            "/plan test the build",
            SlashCommand::Plan("test the build".into()),
        ),
        (
            r#"/recipe inspect {"target":"report"}"#,
            SlashCommand::Recipe(r#"inspect {"target":"report"}"#.into()),
        ),
        (
            "/compact",
            SlashCommand::Compact {
                focus: None,
                method: Some("soft".into()),
            },
        ),
        (
            "/shake",
            SlashCommand::Shake {
                target: "elide".into(),
            },
        ),
        ("/clear", SlashCommand::Clear),
        ("/stop", SlashCommand::Stop),
        ("/dispatch", SlashCommand::Dispatch),
        ("/status", SlashCommand::Status),
        ("/usage", SlashCommand::Usage),
        ("/skills", SlashCommand::Skills),
        ("/mcp", SlashCommand::Mcp),
        ("/tools", SlashCommand::Tools),
        ("/diff", SlashCommand::Diff),
        ("/undo", SlashCommand::Undo),
        ("/redo", SlashCommand::Redo),
        ("/review", SlashCommand::Review),
        ("/doctor", SlashCommand::Doctor),
        ("/help", SlashCommand::Help),
    ];
    let commands = catalog();
    assert_eq!(commands.len(), examples.len());
    for (input, expected) in examples {
        let name = input.split_whitespace().next().unwrap();
        assert!(commands
            .iter()
            .any(|&(command, help)| command == name && !help.is_empty()));
        assert_eq!(parse(input), Ok(expected), "{input}");
    }
}

#[test]
fn invalid_commands_return_useful_errors() {
    let error = parse("/not-a-command").unwrap_err();
    for (name, _) in catalog() {
        assert!(error.contains(name), "{name} missing from {error:?}");
    }
    for input in [
        "",
        "hello",
        " /help",
        "/",
        "/goal",
        "/goal \t\n",
        "/plan \t",
        "/recipe",
        "/stop now",
        "/undo now",
        "/redo now",
    ] {
        assert!(parse(input).is_err(), "{input:?}");
    }
    assert!(parse("/shake files").is_err());
    assert!(parse("/shake images thinking").is_err());
}

#[test]
fn arguments_are_trimmed_and_defaults_are_normalized() {
    assert_eq!(
        parse("/goal\t verify  checks \n"),
        Ok(SlashCommand::Goal("verify  checks".into()))
    );
    assert_eq!(
        parse("/compact  preserve decisions "),
        Ok(SlashCommand::Compact {
            focus: Some("preserve decisions".into()),
            method: Some("soft".into()),
        }),
    );
    assert_eq!(
        parse("/compact remote preserve decisions"),
        Ok(SlashCommand::Compact {
            focus: Some("remote preserve decisions".into()),
            method: Some("soft".into()),
        }),
    );
    for target in ["elide", "images", "thinking"] {
        let input = format!("/shake {target} ");
        assert_eq!(
            parse(&input),
            Ok(SlashCommand::Shake {
                target: target.into()
            })
        );
    }
}

#[test]
fn evaluate_returns_actions_and_describes_requests_not_completion() {
    let cases = [
        (
            "/goal verify checks",
            CommandAction::SetGoal("verify checks".into()),
            "verify checks",
        ),
        ("/plan verify checks", CommandAction::None, "verify checks"),
        ("/stop", CommandAction::Stop, "Stop requested"),
        (
            "/dispatch",
            CommandAction::Dispatch,
            "Dispatch tick requested",
        ),
        (
            "/compact",
            CommandAction::Compact("soft".into(), None),
            "soft",
        ),
        (
            "/compact keep decisions",
            CommandAction::Compact("soft".into(), Some("keep decisions".into())),
            "soft",
        ),
        ("/shake", CommandAction::Shake("elide".into()), "elide"),
        (
            "/shake images",
            CommandAction::Shake("images".into()),
            "images",
        ),
        ("/clear", CommandAction::None, "controller"),
    ];
    for (input, action, response) in cases {
        let outcome = evaluate(parse(input).unwrap(), None);
        assert!(outcome.handled, "{input}");
        assert_eq!(outcome.action, action, "{input}");
        assert!(
            outcome.response.contains(response),
            "{input}: {:?}",
            outcome.response
        );
    }
    assert_eq!(
        evaluate(
            SlashCommand::Compact {
                method: None,
                focus: None
            },
            None
        )
        .action,
        CommandAction::Compact("soft".into(), None)
    );
    assert_eq!(
        evaluate(
            SlashCommand::Compact {
                method: Some("remote".into()),
                focus: None
            },
            None
        )
        .action,
        CommandAction::Compact("remote".into(), None)
    );
}

#[test]
fn informational_commands_defer_to_controller_and_help_lists_commands() {
    for input in [
        "/status", "/usage", "/skills", "/mcp", "/tools", "/diff", "/review", "/doctor",
    ] {
        let outcome = evaluate(parse(input).unwrap(), None);
        assert!(outcome.handled, "{input}");
        assert_eq!(outcome.action, CommandAction::None, "{input}");
        assert!(
            outcome.response.to_lowercase().contains("controller"),
            "{input}: {:?}",
            outcome.response
        );
    }
    let help = evaluate(SlashCommand::Help, None);
    assert!(help.handled);
    assert_eq!(help.action, CommandAction::None);
    for (name, description) in catalog() {
        assert!(help.response.contains(name));
        assert!(help.response.contains(description));
    }
}

#[test]
fn evaluating_commands_does_not_apply_their_actions() {
    let current_goal = "original goal";
    let status = evaluate(SlashCommand::Status, Some(current_goal));
    assert!(status.response.contains(current_goal));
    for (name, _) in catalog() {
        let input = match name {
            "/goal" => "/goal replacement goal",
            "/plan" => "/plan a different plan",
            "/recipe" => "/recipe inspect",
            _ => name,
        };
        let command = parse(input).unwrap();
        let first = evaluate(command.clone(), Some(current_goal));
        let second = evaluate(command, Some(current_goal));
        assert_eq!(first, second, "{input}");
        assert_eq!(
            evaluate(SlashCommand::Status, Some(current_goal)),
            status,
            "{input}"
        );
    }
}
