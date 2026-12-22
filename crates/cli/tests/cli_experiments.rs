//! CLI regressions for `entropy experiment`: the session token comes from the
//! environment and never from argv, request bodies and redemption secrets come
//! from stdin, and the convenience operations reach the local controller
//! state unchanged.

use harness::controller::Controller;
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_entropy-cli"))
}

/// Run the CLI with piped stdin, stdout and stderr and an explicit
/// `ENTROPY_TOKEN` setting. `None` removes the variable so the run has no
/// token at all.
fn run(args: &[&str], stdin: &str, token: Option<&str>) -> Output {
    let mut command = cli();
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match token {
        Some(token) => {
            command.env("ENTROPY_TOKEN", token);
        }
        None => {
            command.env_remove("ENTROPY_TOKEN");
        }
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    drop(child.stdin.take());
    child.wait_with_output().unwrap()
}

/// A state directory with one project, one card and a signed-in owner, the
/// seeding pattern the harness experiment tests use.
fn seeded() -> (std::path::PathBuf, String, String, String) {
    let dir = Controller::scratch("cli-experiments");
    let (project, card, token) = {
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let project = controller.board.create_project("Experiments").unwrap();
        let card = controller
            .board
            .create_card(&project.id, "RMSNorm", "", 0, &[])
            .unwrap();
        let owner = controller
            .auth
            .setup_owner("owner", "fixture-password")
            .unwrap()
            .unwrap();
        (project.id, card.id, owner.token)
    };
    (dir, token, project, card)
}

fn dir_arg(dir: &std::path::Path) -> String {
    format!("--dir={}", dir.display())
}

#[test]
#[ignore = "requires the extracted proof directory in ENTROPY_TAILOR_PROOF"]
fn import_and_replay_extracted_proof() {
    let (dir, token, project, card) = seeded();
    let bundle = std::env::var("ENTROPY_TAILOR_PROOF").unwrap();
    let request = |op: &str, body: &str, extra: &[&str]| {
        let dir = dir_arg(&dir);
        let mut args = vec!["experiment", op, &dir, "--project", &project];
        args.extend_from_slice(extra);
        let out = run(&args, body, Some(&token));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    request("enable", "", &[]);
    request(
        "request",
        &serde_json::json!({"op":"create","card":card,"hypothesis":"Reduce address additions"})
            .to_string(),
        &[],
    );
    let imported = request("import", "", &["--card", &card, "--bundle", &bundle]);
    assert_eq!(imported["replay_only"], true);
    let replay = request(
        "replay",
        "",
        &["--card", &card, "--id", imported["id"].as_str().unwrap()],
    );
    let attempts = replay["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 7);
    assert_eq!(
        attempts.iter().filter(|a| a["status"] == "failed").count(),
        3
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|a| a["session_pass"] == true)
            .count(),
        3
    );
}

#[cfg(target_os = "linux")]
#[test]
fn fleet_enrollment_is_local_owner_only_and_redacts_credentials() {
    let (dir, owner, project, _) = seeded();
    let config = serde_json::json!({"op":"register","project":project,"worker":{"kind":"outbound","queue":"none","id":"frame","token":"fixture-secret-never-print","verifiers":{"loom":"a".repeat(64)}}});
    let args = ["experiment", "fleet", &dir_arg(&dir)];
    let call = |body: &str, token: &str| run(&args, body, Some(token));
    assert!(!call(&config.to_string(), "not-a-session").status.success());
    let out = call(&config.to_string(), &owner);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for out in [out, call(r#"{"op":"list"}"#, &owner)] {
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("frame"));
        assert!(!text.contains("fixture-secret"));
    }
}

#[test]
fn experiment_requests_require_the_environment_token() {
    let (dir, _token, project, _card) = seeded();
    let output = run(
        &[
            "experiment",
            "enable",
            &dir_arg(&dir),
            &format!("--project={project}"),
        ],
        "",
        None,
    );
    assert!(
        !output.status.success(),
        "an experiment run without a token must fail"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ENTROPY_TOKEN"),
        "the error must name the missing token variable, got: {stderr}"
    );
}

#[test]
fn experiment_enable_with_the_owner_token_reports_the_state() {
    let (dir, token, project, _card) = seeded();
    let output = run(
        &[
            "experiment",
            "enable",
            &dir_arg(&dir),
            &format!("--project={project}"),
        ],
        "",
        Some(&token),
    );
    assert!(
        output.status.success(),
        "enable failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let result: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(result["enabled"], serde_json::json!(true));
}

#[test]
fn handbook_search_uses_the_owner_history_snapshot() {
    let (dir, token, project, _) = seeded();
    let call = |action: &str, input: &str| {
        let output = run(
            &[
                "experiment",
                action,
                &dir_arg(&dir),
                &format!("--project={project}"),
            ],
            input,
            Some(&token),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    call("enable", "");
    let history = call("handbook", r#"{"op":"history"}"#);
    let reply = call(
        "request",
        r#"{"op":"handbook","target":"gfx1151","query":"WMMA"}"#,
    );
    assert_eq!(reply["snapshot"], history["history"][0]);
    assert_eq!(reply["hits"][0]["target"], "gfx1151");
}

#[test]
fn experiment_request_reads_one_json_object_from_stdin() {
    let (dir, token, project, card) = seeded();
    let enable = run(
        &[
            "experiment",
            "enable",
            &dir_arg(&dir),
            &format!("--project={project}"),
        ],
        "",
        Some(&token),
    );
    assert!(enable.status.success());

    let create = run(
        &[
            "experiment",
            "request",
            &dir_arg(&dir),
            &format!("--project={project}"),
        ],
        &format!(r#"{{"op":"create","card":"{card}","hypothesis":"Remove address additions"}}"#),
        Some(&token),
    );
    assert!(
        create.status.success(),
        "create failed: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    let inspect = run(
        &[
            "experiment",
            "inspect",
            &dir_arg(&dir),
            &format!("--project={project}"),
            &format!("--card={card}"),
        ],
        "",
        Some(&token),
    );
    assert!(
        inspect.status.success(),
        "inspect failed: {}",
        String::from_utf8_lossy(&inspect.stderr)
    );
    let stdout = String::from_utf8_lossy(&inspect.stdout);
    let result: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(result["card"], serde_json::json!(card));
    assert!(result["experiment"]["hypothesis"]
        .as_str()
        .is_some_and(|text| text.contains("address")));
}

#[test]
fn experiment_request_rejects_stdin_that_is_not_one_object() {
    let (dir, token, project, _card) = seeded();
    for body in ["[1,2]", "not json", ""] {
        let output = run(
            &[
                "experiment",
                "request",
                &dir_arg(&dir),
                &format!("--project={project}"),
            ],
            body,
            Some(&token),
        );
        assert!(
            !output.status.success(),
            "stdin {body:?} must not be accepted as a request"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("stdin"),
            "the error must point at stdin, got: {stderr}"
        );
    }
}

#[test]
fn experiment_import_reports_a_missing_bundle() {
    let (dir, token, project, card) = seeded();
    let missing = dir.join("no-such-bundle.json");
    let output = run(
        &[
            "experiment",
            "import",
            &dir_arg(&dir),
            &format!("--project={project}"),
            &format!("--card={card}"),
            &format!("--bundle={}", missing.display()),
        ],
        "",
        Some(&token),
    );
    assert!(
        !output.status.success(),
        "a missing bundle must fail the import"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("proof bundle not found"),
        "the error must name the missing bundle, got: {stderr}"
    );
}

#[test]
fn experiment_issue_link_rejects_an_unknown_role() {
    let (dir, token, _project, _card) = seeded();
    let output = run(
        &[
            "experiment",
            "issue-link",
            &dir_arg(&dir),
            "--name=alice",
            "--role=wizard",
        ],
        "",
        Some(&token),
    );
    assert!(
        !output.status.success(),
        "an unknown role must be refused before any state changes"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("viewer"),
        "the refusal must list the valid roles, got: {stderr}"
    );
}

#[test]
fn issue_link_then_redeem_link_enrolls_the_account() {
    let (dir, token, _project, _card) = seeded();
    let issued = run(
        &[
            "experiment",
            "issue-link",
            &dir_arg(&dir),
            "--name=alice",
            "--role=operator",
        ],
        "",
        Some(&token),
    );
    assert!(
        issued.status.success(),
        "issue-link failed: {}",
        String::from_utf8_lossy(&issued.stderr)
    );
    let link = String::from_utf8_lossy(&issued.stdout).trim().to_string();
    assert!(
        !link.is_empty() && !link.contains('\n') && !link.contains(' '),
        "the link must be one plain line for piping, got: {link:?}"
    );

    let redeemed = run(
        &["experiment", "redeem-link", &dir_arg(&dir)],
        &format!("{link}\nanalyst-password\n"),
        None,
    );
    assert!(
        redeemed.status.success(),
        "redeem-link failed: {}",
        String::from_utf8_lossy(&redeemed.stderr)
    );

    // The enrolled account can now sign in with the password it chose.
    let controller = Controller::open_quiet(&dir, 1).unwrap();
    let session = controller
        .auth
        .authenticate("alice", "analyst-password")
        .unwrap();
    assert!(
        session.is_some(),
        "the redeemed account must be able to authenticate"
    );
}

#[test]
fn redeem_link_needs_both_secret_lines() {
    let (dir, _token, _project, _card) = seeded();
    let output = run(
        &["experiment", "redeem-link", &dir_arg(&dir)],
        "link-without-a-password\n",
        None,
    );
    assert!(
        !output.status.success(),
        "a link without a password line must fail"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("password"),
        "the error must name the missing password line, got: {stderr}"
    );
}
